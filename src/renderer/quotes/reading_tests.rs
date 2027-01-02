//! A quote counts as the message quoted only where the reader shows both
//! alike.

use super::super::text;
use super::*;

const QUESTION: &str = "<p>Hello Ana,</p><p>would <b>Tuesday</b> or Wednesday suit you? \
    We meet at the station and walk from there.</p><p>Ben</p>";

fn light() -> EmailAppearance {
    EmailAppearance {
        original: false,
        ..EmailAppearance::default()
    }
}

fn dark() -> EmailAppearance {
    EmailAppearance {
        original: false,
        dark: true,
        background: Color::from_rgb8(24, 25, 30),
        foreground: Color::from_rgb8(230, 231, 236),
        link: Color::from_rgb8(140, 180, 255),
    }
}

/// [`super::alike`] with all the time it needs, however busy the machine is.
fn alike(reply: &str, earlier: &str, end: &str, appearance: EmailAppearance) -> bool {
    let limit = Limit {
        stopped: &AtomicBool::new(false),
        until: Instant::now() + Duration::from_secs(600),
    };
    super::alike(reply, earlier, end, false, appearance, &limit)
}

fn words(html: &str) -> String {
    let html = flectar_mail_core::mime::sanitize_html(html);
    text::words(&HtmlDocument::from_html(&html, DocumentConfig::default()))
}

/// Whether `reply` ends with `earlier` and shows it as that does.
fn repeats(reply: &str, earlier: &str) -> bool {
    ends_with(reply, earlier, earlier)
}

/// Whether `reply` ends with `quoted`, and shows it as `earlier` does.
fn ends_with(reply: &str, quoted: &str, earlier: &str) -> bool {
    let end = words(quoted);
    let [reply, earlier] = [reply, earlier].map(flectar_mail_core::mime::sanitize_html);
    let read = |appearance| alike(&reply, &earlier, &end, appearance);
    let light = read(light());
    // The colors of the reader change nothing about these.
    assert_eq!(light, read(dark()), "{reply}");
    light
}

/// Whether a reply that quotes `quoted` shows it as `earlier` shows.
fn is_quote_of(quoted: &str, earlier: &str) -> bool {
    let reply = format!("<p>See my marks below</p><blockquote>{quoted}</blockquote>");
    ends_with(&reply, quoted, earlier)
}

/// Programs write addresses beside links, and lists a footer.
#[test]
fn what_programs_add_and_leave_out_is_no_change() {
    let link = "<a href=\"https://example.com/list\">the list</a>";
    let earlier = format!("<p>Hello <b>Ana</b>,</p><p>here is {link} for today.</p>");
    let with = |link: &str| format!("<p>Hello <b>Ana</b>,</p><p>here is {link} for today.</p>");
    for quoted in [
        format!("{link} &lt;https://example.com/list&gt;"),
        format!("{link} &lt;<a href=\"https://example.com/list\">https://example.com/list</a>&gt;"),
        format!("{link}<font color=\"blue\"> [https://example.com/list]</font>"),
        format!(
            "{link} <span style=\"background:#ffff00\">&lt;https://example.com/list&gt;</span>"
        ),
    ] {
        assert!(is_quote_of(&with(&quoted), &earlier), "{quoted}");
    }
    for quoted in [
        format!("<s>{link}</s> &lt;https://example.com/list&gt;"),
        format!("{link} &lt;https://example.org/list&gt;"),
        "<a href=\"https://example.org/list\">the list</a>".to_owned(),
    ] {
        assert!(!is_quote_of(&with(&quoted), &earlier), "{quoted}");
    }
    let rule = "_".repeat(47);
    let footer = format!(
        "<pre>{rule}\nLake mailing list -- lake@example.com\n\
         To unsubscribe send an email to lake-leave@example.com</pre>"
    );
    assert!(is_quote_of(&format!("{earlier}{footer}"), &earlier));
    assert!(is_quote_of(&earlier, &format!("{earlier}{footer}")));
}

/// Mail services put a link checker before the address.
#[test]
fn a_link_that_is_checked_first_leads_to_the_same_page() {
    let message = |address: &str| format!("<p>Hello</p><p><a href=\"{address}\">The list</a></p>");
    let earlier = message("https://example.com/list");
    let checked = |page: &str| {
        message(&format!(
            "https://eur01.safelinks.protection.outlook.com/?url=https%3A%2F%2F{page}&amp;data=05"
        ))
    };
    assert!(is_quote_of(&checked("example.com%2Flist"), &earlier));
    assert!(is_quote_of(&earlier, &checked("example.com%2Flist")));
    assert!(!is_quote_of(&checked("example.org%2Flist"), &earlier));
}

/// As in a quote of a quote whose own message isn't here.
#[test]
fn marks_around_all_of_it_are_no_change() {
    let earlier = "<p>Bread and <b>milk</b></p><p>Eggs</p>";
    let quote = format!("<blockquote>{earlier}</blockquote>");
    assert!(is_quote_of(&quote, earlier));
    assert!(is_quote_of(earlier, &quote));
    let reply = format!("<p>Yes</p><blockquote><p>Well,</p>{quote}</blockquote>");
    assert!(ends_with(&reply, earlier, earlier));
}

#[test]
fn a_quote_can_begin_at_a_later_line() {
    let last = "<p>We meet at <b>noon</b>.</p><p>Ben</p>";
    let earlier = format!("<p>Hello <i>Ana</i>,</p>{last}");
    assert!(is_quote_of(last, &earlier));
    assert!(!is_quote_of(&last.replace("noon", "<s>noon</s>"), &earlier));
    // Something that can act on what comes after it.
    let floats = format!("<p style=\"float:left\">Hello Ana,</p>{last}");
    assert!(!is_quote_of(last, &floats));
}

#[test]
fn the_same_picture_in_any_size_is_no_change() {
    let picture = |size: &str| {
        format!(
            "<p>Our house</p><p><img src=\"data:image/png;base64,iVBORw0KGgo=\"{size}></p><p>Ben</p>"
        )
    };
    assert!(is_quote_of(
        &picture(" width=\"200\" height=\"100\""),
        &picture("")
    ));
    assert!(is_quote_of("<p>Our house</p><p>Ben</p>", &picture("")));
    assert!(!is_quote_of(
        &picture(" style=\"position:absolute;top:0px;left:-300px\""),
        &picture("")
    ));
}

/// It says nothing of what plain text can't have, but a line through words
/// turns them around.
#[test]
fn a_quote_in_plain_text_has_the_words_alone() {
    let reads = |earlier: &str| {
        let quote = "Hello Ana, we meet at noon. Ben";
        let reply = crate::plain_text_view::compared_document(
            "Yes\n\n> Hello Ana,\n> we meet at noon.\n> Ben\n",
        );
        let limit = Limit {
            stopped: &AtomicBool::new(false),
            until: Instant::now() + Duration::from_secs(600),
        };
        let earlier = flectar_mail_core::mime::sanitize_html(earlier);
        super::alike(&reply, &earlier, quote, true, light(), &limit)
    };
    let message = |time: &str| format!("<p>Hello Ana,</p><p>we meet at {time}.</p><p>Ben</p>");
    for time in [
        "noon",
        "<b>noon</b>",
        "<a href=\"https://example.com\">noon</a>",
        "<span style=\"color:red\">noon</span>",
        "<u>noon</u>",
    ] {
        assert!(reads(&message(time)), "{time}");
    }
    assert!(!reads(&message("<s>noon</s>")));
    assert!(!reads(&message("<span style=\"display:none\">noon</span>")));
    assert!(!reads(&message("one")));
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
        // In the reply, and in the earlier message.
        assert!(!is_quote_of(&hides, &shows), "{hidden}");
        assert!(!is_quote_of(&shows, &hides), "{hidden}");
    }
    // White on a dark ground shows.
    let dark = message("<span style=\"background:#003366;color:#fff\">not</span>");
    assert!(is_quote_of(&dark, &dark));
    // One of the new text's own is no matter.
    let shown = format!(
        "<p>Hi <span style=\"display:none\">you</span></p><blockquote>{QUESTION}</blockquote>"
    );
    assert!(repeats(&shown, QUESTION));
}

#[test]
fn a_style_sheet_that_changes_what_is_read_keeps_the_message_whole() {
    let question = QUESTION.replace("<b>", "<b class=\"x\">");
    let shown = |sheet: &str| {
        format!("<style>{sheet}</style><p>Yes</p><blockquote>{question}</blockquote>")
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
        ".x{display:n\\6fne}",
        ".x{color:#fff}",
    ] {
        assert!(!repeats(&shown(sheet), &question), "{sheet}");
        let earlier = format!("<style>{sheet}</style>{question}");
        assert!(!repeats(&shown(""), &earlier), "{sheet}");
        let head = shown("").replace("<style>", &format!("<head><style>{sheet}"));
        assert!(!repeats(
            &head.replace("</style>", "</style></head>"),
            &question
        ));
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
        assert!(repeats(&shown(sheet), QUESTION), "{sheet}");
    }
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
        ("<ol start=\"1\" type=\"1\">", "<li>"),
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
    }
}

/// A message is quoted within one that is written the other way.
#[test]
fn text_from_right_to_left_is_compared_as_any_other() {
    let words = "<p>שלום Ana, 12 - 3?</p><ol><li>לחם</li><li>חלב</li></ol>";
    let earlier = format!("<div dir=\"rtl\">{words}</div>");
    assert!(is_quote_of(&earlier, &earlier));
    // The first letter tells the same.
    let automatic = format!("<div dir=\"auto\">{words}</div>");
    assert!(is_quote_of(&automatic, &earlier));
    // The other way round the numbers stand on the other side.
    assert!(!is_quote_of(words, &earlier));
    assert!(!is_quote_of(&earlier, words));
    let struck = earlier.replace("Ana", "<s>Ana</s>");
    assert!(!is_quote_of(&struck, &earlier));

    let shown = crate::plain_text_view::compared_document;
    let text = "שלום Ana,\n\n12 - 3?\nHello שלום\n> לחם 2\nאנה";
    let quoted: String = text.lines().map(|line| format!("> {line}\n")).collect();
    let reply = |quoted: &str| shown(&format!("Yes!\n\n{quoted}"));
    assert!(repeats(&reply(&quoted), &shown(text)));
    assert!(!repeats(
        &reply(&quoted.replace("> > לחם", "> לחם")),
        &shown(text)
    ));
    // Answered in HTML.
    let one = "<div dir=\"rtl\">שלום Ana, 12 - 3?</div>";
    assert!(is_quote_of(one, &shown("שלום Ana, 12 - 3?")));
    assert!(!is_quote_of(
        &one.replace("rtl", "ltr"),
        &shown("שלום Ana, 12 - 3?")
    ));
    // On a line of their own the numbers stand in another order.
    let (one, two) = ("<p>שלום 12 - 3</p>", "<p>שלום<br>12 - 3</p>");
    assert!(!is_quote_of(two, one));
    assert!(!is_quote_of(one, two));
    assert!(is_quote_of("<div>שלום</div><div>12 - 3</div>", two));
    // So they do without a letter from there.
    let numbers = |lines: &str| format!("<div dir=\"rtl\">{lines}</div>");
    let (one, two) = (numbers("<p>12 - 3</p>"), numbers("<p>12<br>- 3</p>"));
    assert!(is_quote_of(&one, &one));
    assert!(!is_quote_of(&two, &one));
    assert!(!is_quote_of(&one, &two));
    // Other digits do, and signs that turn the text around them.
    for (begin, rest) in [("١٠", "- ٢٠"), ("\u{202e}12", "- 3"), ("\u{2067}12", "- 3")] {
        let one = format!("<p>{begin} {rest}</p>");
        let two = format!("<p>{begin}<br>{rest}</p>");
        assert!(is_quote_of(&one, &one), "{one:?}");
        assert!(!is_quote_of(&two, &one), "{one:?}");
        assert!(!is_quote_of(&one, &two), "{one:?}");
    }
    assert!(is_quote_of("<p>12<br>- 3</p>", "<p>12 - 3</p>"));
    // Each line of these has a side of its own.
    for lines in [
        "שלום<br>12 - 3",
        "<p>שלום</p>12 - 3",
        "<bdi>שלום</bdi> 12 - 3",
    ] {
        let own = format!("<div style=\"unicode-bidi:plaintext\">{lines}</div>");
        assert!(!is_quote_of(&own, &own), "{lines}");
    }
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
        "font-family:Wingdings",
        "font:12px Webdings",
        "font-feature-settings:\"frac\"",
        "text-shadow:0 0 9px black",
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
        assert!(!is_quote_of(&whole, &earlier), "{style}");
    }
    for style in [
        "transform:scaleX(-1)",
        "clip-path:inset(100%)",
        "position:absolute",
        "line-height:0",
        "text-indent:-9999px",
        "font-size:0.1em",
        "colo\\72:red",
        "width:calc(1px",
    ] {
        let value = message(&format!("<span style='{style}'>100 euros</span>"));
        assert!(!is_quote_of(&value, &earlier), "{style}");
    }
    // Small by small, until nobody can read it.
    let small = "<span style=\"font-size:60%\">";
    let tiny = message(&format!(
        "{}100 euros{}",
        small.repeat(4),
        "</span>".repeat(4)
    ));
    assert!(!is_quote_of(&tiny, &earlier));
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

/// An element that no message shows counts where a style makes it show.
#[test]
fn an_element_that_is_not_read_counts_where_it_shows() {
    let earlier = "<p>Dear Ana,</p><p>We pay 100 today.</p>";
    let reads = |quoted: &str| {
        let reply = format!("<p>Yes</p><blockquote>{quoted}</blockquote>");
        alike(&reply, earlier, &words(earlier), light())
    };
    for tag in ["title", "style"] {
        let element = |style: &str| format!("<{tag}{style}>p{{}}</{tag}>");
        let shown = element(" style=\"display:block\"");
        for at in ["today.", "today.</p>", "Dear Ana,", "Dear Ana,</p>"] {
            let with = |element: &str| earlier.replace(at, &format!("{at}{element}"));
            assert!(!reads(&with(&shown)), "{tag} after {at}");
            assert!(reads(&with(&element(""))), "{tag} after {at}");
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
            "<table width=\"100%\" border=\"0\" cellspacing=\"0\" cellpadding=\"0\"><tbody><tr>\
             <td valign=\"top\">{earlier}</td></tr></tbody></table>"
        ),
        format!("<div style=\"margin: 0px; padding: 0px; border: 0px none;\"><br>{earlier}</div>"),
    ] {
        assert!(is_quote_of(&quoted, earlier), "{quoted}");
    }
    // One that marks a quote with a line of its own.
    let ruled = format!(
        "<div style=\"font-family:Verdana;color:#000000;font-size:12.0px;\"><div \
         style=\"margin:10px 5px 5px 10px; padding: 10px 0 10px 10px; border-left:2px solid \
         #C3D9E5; word-wrap: break-word;\">{earlier}</div></div>"
    );
    assert!(repeats(&format!("<p>Yes</p>{ruled}"), earlier));
}

#[test]
fn a_style_sheet_with_letters_or_rules_of_its_own_keeps_the_message_whole() {
    let shown = |sheet: &str| {
        format!("<style>{sheet}</style><p>Yes</p><blockquote>{QUESTION}</blockquote>")
    };
    for sheet in [
        "@import url(https://example.com/a.css);",
        "@counter-style x{system:cyclic;symbols:\"9\"}",
        "p{text-transform:uppercase}",
        "b{font-family:Wingdings}",
        "p{direction:rtl}",
        "p{margin-top:-30px}",
        "p{letter-spacing:9px}",
    ] {
        assert!(!repeats(&shown(sheet), QUESTION), "{sheet}");
    }
    for sheet in [
        "@font-face{font-family:Calibri;panose-1:2 15 5 2 2 2 4 3 2 4;}",
        "@list l0{mso-list-id:1;} @list l0:level1{mso-level-text:\"%1.\";}",
        "p{margin-top:0;margin-bottom:0;}",
        "@font-face{font-family:Arial;src:url(https://example.com/a.woff)}",
        "a:visited{color:#954F72;text-decoration:underline} span.x{font-family:Calibri}",
    ] {
        assert!(repeats(&shown(sheet), QUESTION), "{sheet}");
    }
}

/// What a rule of a style sheet does counts, and not what it says.
#[test]
fn a_style_sheet_counts_where_its_rules_apply() {
    let message = |sheet: &str, class: &str| {
        format!("<style>{sheet}</style><p>We pay <span class=\"{class}\">100</span> today.</p>")
    };
    let earlier = message("", "x");
    for sheet in [
        ".x{text-decoration:line-through}",
        "p > span{background:yellow}",
        "span{color:red;color:nonsense}",
        "span{color:red!important} .x{color:black}",
        "p :first-child{font-weight:bold}",
        "@media (min-width:1px){span{color:red}}",
        "@supports (color:red){span{color:red}}",
    ] {
        assert!(!is_quote_of(&message(sheet, "x"), &earlier), "{sheet}");
        assert!(!is_quote_of(&earlier, &message(sheet, "x")), "{sheet}");
    }
    for sheet in [
        ".y{text-decoration:line-through}",
        "span{color:red;color:black}",
        "span{color:red} .x{color:black}",
        "span{nonsense:1}",
    ] {
        assert!(is_quote_of(&message(sheet, "x"), &earlier), "{sheet}");
    }
    // It may stand in a sheet in the one and at the word in the other.
    let bold = "<p>We pay <b>100</b> today.</p>";
    assert!(is_quote_of(&message(".x{font-weight:700}", "x"), bold));
}

#[test]
fn a_table_counts_with_its_rows_and_columns() {
    let table = |begin: &str| {
        format!(
            "<p>The offer</p>{begin}<tr><td>Bread</td><td>2</td></tr>\
             <tr><td>Milk</td><td>3</td></tr></table>"
        )
    };
    let earlier = table("<table>");
    assert!(is_quote_of(&earlier, &earlier));
    // Its place, its lines and the room in it are no change.
    let framed = table("<table border=\"1\" cellpadding=\"4\" align=\"left\">");
    assert!(is_quote_of(&framed, &framed));
    let roomy = table("<table cellpadding=\"4\" style=\"margin:9px\">");
    assert!(is_quote_of(&roomy, &earlier));
    for other in [
        table("<table dir=\"rtl\">"),
        earlier.replace("<td>2</td></tr><tr>", "<td>2</td>"),
        earlier.replace("<td>Bread", "<td colspan=\"2\">Bread"),
        earlier.replace("<td>Bread", "<td rowspan=\"2\">Bread"),
        earlier.replace("<td>Bread</td>", "<td>Bread</td><td></td>"),
        earlier.replace("<tr><td>Bread", "<tr style=\"display:block\"><td>Bread"),
        earlier.replace("<table>", "<table style=\"display:flex\">"),
        earlier.replace("td>", "div>"),
    ] {
        assert!(!is_quote_of(&other, &earlier), "{other}");
        assert!(!is_quote_of(&earlier, &other), "{other}");
    }
    // Text in a table without a cell of its own stands beside the cells.
    let part =
        |display: &str, content: &str| format!("<div style=\"display:{display}\">{content}</div>");
    let cell = |words: &str| part("table-cell", words);
    let beside = part("table", &format!("Bread{}", cell("2")));
    let below = "<p>Bread</p><p>2</p>";
    assert!(!is_quote_of(&beside, below));
    assert!(!is_quote_of(below, &beside));
}

/// What a table's column holds isn't shown, and a word set as a part of a table
/// leaves its sentence.
#[test]
fn text_that_gets_no_line_keeps_the_message_whole() {
    let message = |not: &str| format!("<p>Dear Ana,</p><p>We will {not} come.</p>");
    let plain = message("not");
    for display in [
        "table",
        "inline-table",
        "table-row-group",
        "table-column",
        "table-column-group",
    ] {
        let other = message(&format!("<span style=\"display:{display}\">not</span>"));
        assert!(!is_quote_of(&other, &plain), "{display}");
        assert!(!is_quote_of(&plain, &other), "{display}");
    }
    let plain = "<p>Dear Ana,</p><p>We will not come.</p>";
    let table = |style: &str| {
        format!(
            "<p>Dear Ana,</p><table><tbody style=\"{style}\"><tr><td>We will not come.</td></tr>\
             </tbody></table>"
        )
    };
    let set = table("display:table-column");
    assert!(!is_quote_of(&set, plain));
    assert!(!is_quote_of(plain, &set));
    assert!(!is_quote_of(&set, &set));
    // A table in a table shows its text, as a row group does.
    for style in ["", "display:table"] {
        assert!(is_quote_of(&table(style), plain), "{style}");
        assert!(is_quote_of(plain, &table(style)), "{style}");
    }
    // Text in every place where it gets a line.
    let columns = "<table><caption>Prices</caption><colgroup><col width=\"90\"><col></colgroup>\
        <thead><tr><th>What</th><th>How many</th></tr></thead><tbody><tr><td>Bread</td>\
        <td><table><tr><td>2</td></tr></table></td></tr></tbody></table>\
        <div>Milk <b>and <p>eggs</p> too</b><ul><li>Salt</li></ul></div>";
    assert!(is_quote_of(columns, columns));
    // As deep as the reader shows.
    let (begin, end) = ("<table><tr><td>", "</td></tr></table>");
    let deep = format!("{}{plain}{}", begin.repeat(20), end.repeat(20));
    assert!(is_quote_of(&deep, plain));
}

#[test]
fn a_caption_counts_with_its_side() {
    let table = |caption: &str| {
        format!(
            "<table><caption{caption}>Prices</caption><tr><td>Bread</td><td>2</td></tr></table>"
        )
    };
    let below = table(" style=\"caption-side:bottom\"");
    assert!(is_quote_of(&table(""), &table("")));
    assert!(!is_quote_of(&below, &table("")));
    assert!(!is_quote_of(&table(""), &below));
}

/// Programs put what they quote into a table of one cell.
#[test]
fn a_table_of_one_cell_changes_nothing() {
    let earlier = "<p>Hello Ana,</p><p>would Tuesday suit you?</p>";
    let within = format!("<table><tr><td>{earlier}</td></tr></table>");
    assert!(is_quote_of(&within, earlier));
    assert!(is_quote_of(earlier, &within));
    // Two of them stand beside each other, whatever they stand in.
    let within = "<table><tr><td><div style=\"display:table-cell\">Bread</div>\
         <div style=\"display:table-cell\">2</div></td></tr></table>";
    let blocks = "<table><tr style=\"display:block\"><td>Bread</td><td>2</td></tr></table>";
    for row in [within, blocks] {
        assert!(!is_quote_of(row, "<p>Bread</p><p>2</p>"), "{row}");
    }
    assert!(is_quote_of(within, within));
}

#[test]
fn items_are_numbered_by_the_element_they_stand_in() {
    let earlier = "<ol><li>Bread</li><li>Milk</li><li>Eggs</li></ol>";
    assert!(is_quote_of(earlier, earlier));
    for other in [
        "<ol><li>Bread</li><div><li>Milk</li><li>Eggs</li></div></ol>",
        "<ol><li>Bread<ol><li>Milk</li></ol></li><li>Eggs</li></ol>",
        "<ol><li>Bread</li><li style=\"display:block\">Milk</li><li>Eggs</li></ol>",
    ] {
        assert!(!is_quote_of(other, earlier), "{other}");
        assert!(!is_quote_of(earlier, other), "{other}");
    }
}

/// Nobody can tell from its address what a picture shows.
#[test]
fn a_picture_behind_the_text_or_in_its_place_keeps_the_message_whole() {
    for style in [
        "background:url(cid:a)",
        "background-image:url(https://example.com/a.png)",
        "background-image:linear-gradient(red,red)",
        "list-style-image:url(cid:a)",
        "content:url(https://example.com/a.png)",
    ] {
        let message = format!("<ul style='{style}'><li>100 euros</li></ul>");
        assert!(!is_quote_of(&message, &message), "{style}");
    }
}

#[test]
fn parts_in_another_order_are_new() {
    let row = |style: &str| {
        format!("<div style=\"{style}\"><div>Bread</div><div>Milk</div></div><p>Ben</p>")
    };
    let earlier = row("");
    for style in [
        "display:flex",
        "display:flex;flex-direction:column-reverse",
        "display:grid",
    ] {
        assert!(!is_quote_of(&row(style), &earlier), "{style}");
        assert!(!is_quote_of(&earlier, &row(style)), "{style}");
        assert!(is_quote_of(&row(style), &row(style)), "{style}");
    }
    let ordered = row("display:flex").replace("<div>Milk", "<div style=\"order:-1\">Milk");
    assert!(!is_quote_of(&ordered, &row("display:flex")));
}

/// These depend on the size of the window or of what is around them.
#[test]
fn heights_of_any_unit_are_new() {
    let message = |style: &str| format!("<div style=\"{style}\">We pay 100 today.</div>");
    for style in ["height:1vh", "max-height:1%", "height:0", "max-height:2em"] {
        assert!(!is_quote_of(&message(style), &message("")), "{style}");
        assert!(!is_quote_of(&message(""), &message(style)), "{style}");
    }
}

#[test]
fn small_text_is_new_and_large_text_is_not() {
    let message = |size: &str| {
        format!("<p>We pay 100 <span style=\"font-size:{size}\">or 200</span> today.</p>")
    };
    for size in ["8px", "6pt", "50%", "0.5em"] {
        assert!(!is_quote_of(&message(size), &message("1em")), "{size}");
    }
    for size in ["9px", "7pt", "11pt", "xx-large"] {
        assert!(is_quote_of(&message(size), &message("1em")), "{size}");
    }
}

/// It can put a part of the text where nobody looks.
#[test]
fn a_great_deal_of_room_keeps_the_message_whole() {
    let message = |style: &str| format!("<div style=\"{style}\"><p>We pay 100 today.</p></div>");
    for style in ["margin-left:20px", "padding:40px", "line-height:3"] {
        assert!(is_quote_of(&message(style), &message("")), "{style}");
    }
    for style in ["margin-left:2000px", "padding:40em", "line-height:30"] {
        assert!(!is_quote_of(&message(style), &message("")), "{style}");
        assert!(!is_quote_of(&message(""), &message(style)), "{style}");
    }
    let (begin, end) = ("<div style=\"margin-left:90px\">", "</div>");
    let within = |depth| format!("{}<p>Yes</p>{}", begin.repeat(depth), end.repeat(depth));
    assert!(is_quote_of(&within(2), &within(1)));
    assert!(!is_quote_of(&within(9), &within(9)));
}

/// Someone took off the end of what they quote.
#[test]
fn what_an_earlier_message_goes_on_with_counts_only_where_it_acts_on_the_quote() {
    let quoted = "<p>Hello Ana,</p><p>would Tuesday suit you?</p>";
    let end = words(quoted);
    let reply = format!("<p>Yes</p><blockquote>{quoted}</blockquote>");
    let goes_on = |rest: &str| {
        let earlier = format!("{quoted}{rest}");
        alike(&reply, &earlier, &end, light())
    };
    assert!(goes_on("<p>Ben</p>"));
    assert!(!goes_on("<div style=\"margin-top:-40px\">Ben</div>"));
}

/// They can stand for the columns of a table.
#[test]
fn rows_of_spaces_count_with_their_place() {
    let earlier = "<pre>Bread 2\nMilk 3</pre>";
    assert!(is_quote_of(earlier, earlier));
    for spaces in ["   ", "\t", " &nbsp; "] {
        let other = earlier.replace("Bread ", &format!("Bread{spaces}"));
        assert!(!is_quote_of(&other, earlier), "{spaces:?}");
        assert!(is_quote_of(&other, &other), "{spaces:?}");
        let longer = other.replace(spaces, &spaces.repeat(2));
        assert!(!is_quote_of(&longer, &other), "{spaces:?}");
    }
    let line = |line: &str| format!("<pre>{line}</pre>");
    assert!(!is_quote_of(&line("a b   c"), &line("a   b c")));
    let narrow = "<pre style=\"font-family:Arial\">a   b c</pre>";
    assert!(!is_quote_of(narrow, &line("a   b c")));
    // At the begin of a line they set it in.
    let set_in = "<pre>    Bread 2\nMilk 3</pre>";
    assert!(!is_quote_of(set_in, earlier));
    assert!(is_quote_of(set_in, set_in));
    // Few of them don't, nor those that show as one.
    assert!(is_quote_of("<pre>  Bread 2\nMilk 3</pre>", earlier));
    assert!(is_quote_of("<p>Bread     2</p><p>Milk 3</p>", earlier));
}

/// The dark look can change the one message and not the other.
#[test]
fn the_colors_of_the_reader_count() {
    let message = |style: &str| {
        format!("<p>Dear Ana,</p><p>We pay <span style=\"{style}\">100</span> today.</p>")
    };
    let (quoted, earlier) = (message("color:#333"), message("color:#333"));
    let reply = format!("<p>Yes</p><blockquote>{quoted}</blockquote>");
    let end = words(&earlier);
    for appearance in [light(), dark()] {
        assert!(alike(&reply, &earlier, &end, appearance));
        let ended = |stopped, until| {
            let stopped = &AtomicBool::new(stopped);
            !super::alike(
                &reply,
                &earlier,
                &end,
                false,
                appearance,
                &Limit { stopped, until },
            )
        };
        assert!(ended(true, Instant::now() + LONGEST * 600));
        assert!(ended(false, Instant::now()));
    }
    // Then nobody knows whether it is alike.
    let answer = |alike, stopped, until| {
        let stopped = &AtomicBool::new(stopped);
        Limit { stopped, until }.answer(alike)
    };
    let later = Instant::now() + LONGEST * 600;
    assert_eq!(answer(false, false, later), Some(false));
    assert_eq!(answer(false, true, later), None);
    assert_eq!(answer(false, false, Instant::now()), None);
    assert_eq!(answer(true, false, Instant::now()), Some(true));
    // It shows on the sender's page and not on the reader's.
    let page = "background:#181818;color:#fff";
    let shown = format!("<div style=\"{page}\">{earlier}</div>");
    assert!(!is_quote_of(&shown, &earlier));
    // The color of the reader's own page, which a program gives all of a quote
    // or a link.
    let page = "color:#18191e";
    let whole = format!("<div style=\"{page}\">{QUESTION}</div>");
    let linked = |style: &str| {
        format!("<p>We pay <a href=\"https://example.com/a\"{style}>100</a> today.</p>")
    };
    let link = linked(&format!(" style=\"{page}\""));
    for (quoted, earlier) in [(whole, QUESTION.to_owned()), (link, linked(""))] {
        let reply = format!("<p>Yes</p><blockquote>{quoted}</blockquote>");
        let read = |appearance| alike(&reply, &earlier, &words(&earlier), appearance);
        assert!(read(light()), "{quoted}");
        assert!(!read(dark()), "{quoted}");
    }
}

#[test]
fn plain_text_is_compared_as_the_reader_shows_it() {
    let text = "Hello Ana,\n\nwould Tuesday suit you?\nSee https://example.com/a\n\n-- \nBen";
    let quoted: String = text.lines().map(|line| format!("> {line}\n")).collect();
    let shown = crate::plain_text_view::compared_document;
    let earlier = shown(text);
    let reply = shown(&format!("Yes!\n\n{quoted}"));
    assert!(repeats(&reply, &earlier));
    // Answered by a program that writes HTML, and the other way around.
    let html = "<div>Hello Ana,</div><div><br></div><div>would Tuesday suit you?</div>\
                <div>See <a href=\"https://example.com/a\">https://example.com/a</a></div>\
                <div>--</div><div>Ben</div>";
    assert!(is_quote_of(html, &earlier));
    assert!(repeats(&reply, html));
    let struck = html.replace("Tuesday", "<s>Tuesday</s>");
    assert!(!is_quote_of(&struck, &earlier));
    assert!(!repeats(&reply, &struck));
}

/// Every property that the engine knows counts but for these, and each of them
/// only at some values.
#[test]
fn the_exceptions_are_these_and_no_others() {
    let mut document = HtmlDocument::from_html(
        "<div>a</div><span>b</span><table><tr><td>c</td></tr></table>",
        DocumentConfig {
            ua_stylesheets: crate::renderer::email_user_agent_sheets(),
            ..DocumentConfig::default()
        },
    );
    document.resolve_stylist(0.0);
    let styles = ["div", "span", "td"].map(|name| {
        let id = document.query_selector(name).unwrap().unwrap();
        document
            .get_node(id)
            .unwrap()
            .primary_styles()
            .unwrap()
            .clone()
    });
    let values = [
        "", "0px", "10px", "16px", "20px", "100%", "auto", "none", "normal", "1", "relative",
        "isolate", "0px 0px", "solid", "red", "middle", "url(a)",
    ];
    let mut harmless: Vec<&str> = USUAL
        .iter()
        .map(|(property, _)| property.name())
        .filter(|name| {
            styles
                .iter()
                .any(|style| values.iter().any(|value| is_harmless(name, value, style)))
        })
        .collect();
    harmless.sort_unstable();
    assert_eq!(
        harmless,
        [
            "-x-lang",
            "alignment-baseline",
            "background-color",
            "baseline-shift",
            "border-bottom-color",
            "border-bottom-style",
            "border-bottom-width",
            "border-collapse",
            "border-left-color",
            "border-left-style",
            "border-left-width",
            "border-right-color",
            "border-right-style",
            "border-right-width",
            "border-spacing",
            "border-top-color",
            "border-top-style",
            "border-top-width",
            "bottom",
            "box-sizing",
            "caret-color",
            "color",
            "cursor",
            "direction",
            "display",
            "font-size",
            "height",
            "left",
            "line-break",
            "line-height",
            "list-style-type",
            "margin-bottom",
            "margin-left",
            "margin-right",
            "margin-top",
            "max-width",
            "overflow-wrap",
            "padding-bottom",
            "padding-left",
            "padding-right",
            "padding-top",
            "position",
            "right",
            "table-layout",
            "text-align",
            "text-align-last",
            "text-decoration-color",
            "text-decoration-line",
            "text-decoration-style",
            "top",
            "transition-behavior",
            "transition-delay",
            "transition-duration",
            "transition-property",
            "transition-timing-function",
            "unicode-bidi",
            "white-space-collapse",
            "width",
            "word-break",
        ]
    );
    let mut unknown: Vec<&str> = USUAL
        .iter()
        .map(|(property, _)| property.name())
        .filter(|name| is_unknown(name))
        .collect();
    unknown.sort_unstable();
    assert_eq!(
        unknown,
        [
            "background-image",
            "border-image-source",
            "clip",
            "clip-path",
            "color-scheme",
            "content",
            "list-style-image",
            "mask-image",
            "position",
            "visibility",
        ]
    );
}

/// The sign before an item is drawn with the style of the item.
#[test]
fn the_sign_of_an_item_counts_with_its_style() {
    let list = |item: &str, text: &str| {
        format!("<ul><li style=\"{item}\"><span style=\"{text}\">Bread</span></li></ul>")
    };
    let earlier = list("", "");
    for (item, text) in [
        ("color:red", "color:black"),
        ("font-weight:bold", "font-weight:normal"),
        ("font-size:3px", "font-size:16px"),
    ] {
        let other = list(item, text);
        assert!(!is_quote_of(&other, &earlier), "{other}");
        assert!(!is_quote_of(&earlier, &other), "{other}");
    }
    let red = list("color:red", "color:black");
    assert!(is_quote_of(&red, &red));
    assert!(!is_quote_of(&red, &red.replace("red", "blue")));
    // It can't be seen.
    let white = list("color:white", "color:black");
    assert!(!is_quote_of(&white, &white));
    // A list has none before it, wherever it stands.
    let within = "<ol><li>Bread</li><ol><li>Milk</li></ol><li>Eggs</li></ol>";
    assert!(is_quote_of(within, within));
    assert!(!is_quote_of(
        within,
        "<ol><li>Bread</li><li>Milk</li><li>Eggs</li></ol>"
    ));
    // Nor one that a style makes an item.
    let styled = "<ol><li>Bread</li><ol style=\"display:list-item\">Milk</ol><li>Eggs</li></ol>";
    assert!(is_quote_of(styled, styled));
    assert!(!is_quote_of(
        styled,
        "<ol><li>Bread</li><li>Milk</li><li>Eggs</li></ol>"
    ));
}

/// The block sets the lines, whatever an element in it goes back to.
#[test]
fn the_values_of_the_block_count_beside_those_of_the_text() {
    let message = |block: &str, text: &str| {
        format!(
            "<p>Dear Ana,</p><p style=\"{block}\"><span style=\"{text}\">We pay 10 - 20 \
             today.</span></p>"
        )
    };
    let earlier = message("", "");
    for (block, text) in [
        ("text-indent:-90px", "text-indent:0"),
        ("direction:rtl", "direction:ltr"),
        ("letter-spacing:9px", "letter-spacing:normal"),
    ] {
        let other = message(block, text);
        assert!(!is_quote_of(&other, &earlier), "{block}");
        assert!(!is_quote_of(&earlier, &other), "{block}");
        assert!(is_quote_of(&other, &other), "{block}");
    }
}

#[test]
fn a_cell_without_words_counts_with_its_color() {
    let table = |style: &str| {
        format!(
            "<table><tr><td>Bread</td><td style=\"{style}\">&nbsp;</td></tr>\
             <tr><td>Milk</td><td>2</td></tr></table>"
        )
    };
    let green = table("background:green");
    assert!(is_quote_of(&green, &green));
    assert!(!is_quote_of(&table("background:red"), &green));
    assert!(!is_quote_of(&table(""), &green));
    // Around a word with a ground of its own, too.
    let word = "<span style=\"background:white\">Open</span>";
    let around = |style: &str| table(style).replace("&nbsp;", word);
    let red = around("background:red");
    assert!(is_quote_of(&red, &red));
    assert!(!is_quote_of(&around("background:green"), &red));
}

/// One block stands out from a page whose others have a ground of their own.
#[test]
fn the_color_of_the_page_counts_beside_the_blocks() {
    let page = |second: &str| {
        format!(
            "<style>body{{background:yellow}}</style><p style=\"background:white\">Bread</p>\
             <p style=\"background:{second}\">Milk</p>"
        )
    };
    let earlier = "<p>Bread</p><p>Milk</p>";
    assert!(!is_quote_of(&page("none"), earlier));
    assert!(!is_quote_of(&page("none"), &page("white")));
    assert!(is_quote_of(&page("none"), &page("none")));
}

/// What one sees behind the text is what counts, whichever element sets it.
#[test]
fn what_is_behind_the_text_counts() {
    let message = |style: &str| {
        format!("<div style=\"{style}\"><p>Dear Ana,</p><p>We pay 100 today.</p></div>")
    };
    let earlier = message("");
    for style in ["background:yellow", "background:rgba(255,255,0,0.5)"] {
        assert!(!is_quote_of(&message(style), &earlier), "{style}");
        assert!(is_quote_of(&message(style), &message(style)), "{style}");
    }
    for style in ["background:white", "background:rgba(255,255,0,0)"] {
        assert!(is_quote_of(&message(style), &earlier), "{style}");
    }
}

/// The engine begins the lines of a text anew in each block, and a line has
/// the color of the element that sets it.
#[test]
fn lines_through_text_count_as_they_are_drawn() {
    let message = |value: &str| format!("<p>Dear Ana,</p><div>We pay {value} today.</div>");
    let struck = message("<s>100</s>");
    let red = message("<s style=\"text-decoration-color:red\">100</s>");
    assert!(!is_quote_of(&red, &struck));
    assert!(is_quote_of(&red, &red));
    let within = message("<s style=\"color:red\"><span style=\"color:black\">100</span></s>");
    assert!(!is_quote_of(&within, &struck));
    assert!(is_quote_of(&within, &within));
    // Those of a block, and those around one, aren't always drawn.
    let line = "text-decoration:line-through";
    for not_always in [
        "<s><div>We pay 100 today.</div></s>".to_owned(),
        format!("<div style=\"{line}\">We pay 100 today.</div>"),
        format!("<div style=\"{line}\">We pay 100 today.<p></p></div>"),
        "<s>We pay <span style=\"display:inline-block\">100</span> today.</s>".to_owned(),
    ] {
        assert!(!is_quote_of(&not_always, "<div>We pay 100 today.</div>"));
        assert!(!is_quote_of(&not_always, &not_always), "{not_always}");
    }
}

#[test]
fn a_box_that_cuts_off_keeps_the_message_whole() {
    let message = |style: &str| format!("<div style=\"{style}\">We pay 100 today.</div>");
    for style in [
        "overflow:hidden;width:50px",
        "overflow:hidden;max-width:50px",
        "overflow:auto;height:9px",
        "overflow-y:scroll;max-height:9px",
    ] {
        assert!(!is_quote_of(&message(style), &message(style)), "{style}");
    }
    let hidden = message("overflow:hidden");
    assert!(is_quote_of(&hidden, &hidden));
    // Text can leave one that cuts off nothing, too.
    for style in ["height:9px", "max-height:2em", "height:200px"] {
        assert!(!is_quote_of(&message(style), &message(style)), "{style}");
    }
    // A cell grows with its text.
    let table =
        |style: &str| format!("<table><tr><td style=\"{style}\">Bread</td><td>2</td></tr></table>");
    assert!(is_quote_of(&table("height:20px"), &table("")));
    let cut = table("height:20px;overflow:hidden");
    assert!(is_quote_of(&cut, &cut));
    // So does a row.
    let row = |style: &str| table("").replace("<tr>", &format!("<tr{style}>"));
    for style in [" height=\"20\"", " style=\"height:15pt\""] {
        assert!(is_quote_of(&row(style), &row(style)), "{style}");
        assert!(is_quote_of(&row(style), &table("")), "{style}");
    }
    let not_in_a_row = row(" style=\"display:block;height:9px\"");
    assert!(!is_quote_of(&not_in_a_row, &not_in_a_row));
}

#[test]
fn a_rule_of_any_width_keeps_no_message_whole() {
    let message = |style: &str| {
        format!("<p>We pay 100.</p><hr style=\"display:inline-block;{style}\"><p>Ben</p>")
    };
    for style in ["width:98%", "width:200px", "width:98%;height:1px"] {
        let shown = message(style);
        assert!(is_quote_of(&shown, &shown), "{style}");
    }
    assert!(!is_quote_of(
        &message("width:98%"),
        "<p>We pay 100.</p><p>Ben</p>"
    ));
}

#[test]
fn links_that_lead_elsewhere_are_new() {
    let message = |address: &str, text: &str| {
        format!("<p>Dear Ana,</p><p>See <a href=\"{address}\">{text}</a> today.</p>")
    };
    let earlier = message("https://example.com/", "https://example.com");
    // The same address, written in another way.
    let same = message("https://EXAMPLE.com", "https://example.com");
    assert!(is_quote_of(&same, &earlier));
    for address in [
        "http://example.com/",
        "https://example.org/",
        "https://example.com/a",
    ] {
        let other = message(address, "https://example.com");
        assert!(!is_quote_of(&other, &earlier), "{address}");
        assert!(!is_quote_of(&earlier, &other), "{address}");
    }
    // Its look alone makes no link.
    let looks = "<p>Dear Ana,</p><p>See <span style=\"color:#06c;text-decoration:underline\">\
                 https://example.com</span> today.</p>";
    assert!(!is_quote_of(looks, &earlier));
    assert!(!is_quote_of(
        looks,
        "<p>Dear Ana,</p><p>See https://example.com today.</p>"
    ));
}

/// Programs turn an address in the text into a link to it.
#[test]
fn an_address_that_links_to_itself_is_no_change() {
    let message = |text: &str| format!("<p>Dear Ana,</p><p>See {text} today.</p>");
    let link = |address: &str, text: &str| message(&format!("<a href=\"{address}\">{text}</a>"));
    for (address, text) in [
        ("https://example.com/a", "https://example.com/a"),
        ("https://example.com/", "https://example.com"),
        ("https://www.example.com/a", "www.example.com/a"),
        ("mailto:ben@example.org", "ben@example.org"),
        (
            "https://example.com/?a=1&amp;b=2",
            "https://example.com/?a=1&amp;b=2",
        ),
    ] {
        let (linked, bare) = (link(address, text), message(text));
        assert!(is_quote_of(&linked, &bare), "{text}");
        assert!(is_quote_of(&bare, &linked), "{text}");
        let marked = link(address, &format!("<s>{text}</s>"));
        assert!(!is_quote_of(&marked, &bare), "{text}");
    }
    for (address, text) in [
        ("https://example.com/b", "https://example.com/a"),
        ("https://example.org/a", "https://example.com/a"),
        ("http://example.com/a", "https://example.com/a"),
        ("https://example.com/a?b=1", "https://example.com/a"),
        ("https://example.com/a", "example.com/a"),
        ("https://example.com/a", "https://example.com/"),
        ("https://example.com/a", "the list"),
        ("https://example.com/a", "at https://example.com/a"),
        ("mailto:ana@example.org", "ben@example.org"),
        (
            "mailto:ben@example.org?cc=ana@example.org",
            "ben@example.org",
        ),
    ] {
        let (linked, bare) = (link(address, text), message(text));
        assert!(!is_quote_of(&linked, &bare), "{address} {text}");
        assert!(!is_quote_of(&bare, &linked), "{address} {text}");
        assert!(is_quote_of(&linked, &linked), "{address} {text}");
    }
    // Characters that the words are compared without, or as another, count in
    // an address, in HTML and in plain text.
    for (plain, other) in [
        (
            "https://example.com/the-list",
            "https://example.com/the\u{2011}list",
        ),
        (
            "https://example.com/the-list",
            "https://example.com/the-\u{ad}list",
        ),
        (
            "https://example.com/the-list",
            "https://example.com/the-\u{200b}list",
        ),
        ("the-list@example.org", "the\u{2011}list@example.org"),
        ("the-list@example.org", "the-\u{ad}list@example.org"),
    ] {
        let to = |address: &str| match address.contains("://") {
            true => address.to_owned(),
            false => format!("mailto:{address}"),
        };
        let linked = |address: &str| link(&to(address), address);
        assert!(is_quote_of(&linked(plain), &linked(plain)), "{plain}");
        assert!(is_quote_of(&linked(other), &linked(other)), "{other:?}");
        for earlier in [linked(plain), message(plain)] {
            assert_eq!(words(&linked(other)), words(&earlier));
            assert!(!is_quote_of(&linked(other), &earlier), "{other:?}");
            assert!(!is_quote_of(&earlier, &linked(other)), "{other:?}");
        }
        let shown = crate::plain_text_view::compared_document;
        let [plain, other] = [plain, other].map(|address| format!("See {address} today."));
        let reply = |quoted: &str| shown(&format!("Yes!\n\n> {quoted}\n"));
        assert!(repeats(&reply(&plain), &shown(&plain)), "{plain}");
        assert!(repeats(&reply(&other), &shown(&other)), "{other:?}");
        assert!(!repeats(&reply(&other), &shown(&plain)), "{other:?}");
        assert!(!repeats(&reply(&plain), &shown(&other)), "{other:?}");
    }
    // The words that it hides are not those of the address.
    let hides = link(
        "https://example.com/a",
        "https://example.com/a<span style=\"display:none\">b</span>",
    );
    assert!(!is_quote_of(&hides, &message("https://example.com/a")));
}

/// They say who wrote what.
#[test]
fn quotes_within_the_quote_count() {
    let earlier = "<p>Bread</p><blockquote><p>Milk</p></blockquote><p>Eggs</p>";
    assert!(is_quote_of(earlier, earlier));
    for other in [
        "<p>Bread</p><p>Milk</p><p>Eggs</p>",
        "<blockquote><p>Bread</p><p>Milk</p></blockquote><p>Eggs</p>",
        "<p>Bread</p><blockquote><p>Milk</p><p>Eggs</p></blockquote>",
        "<p>Bread</p><blockquote><blockquote><p>Milk</p></blockquote></blockquote><p>Eggs</p>",
    ] {
        assert!(!is_quote_of(other, earlier), "{other}");
        assert!(!is_quote_of(earlier, other), "{other}");
    }
    let shown = crate::plain_text_view::compared_document;
    let text = shown("Bread\n\n> Milk\n\nEggs\n");
    let reply = |quote: &str| shown(&format!("Yes!\n\n{quote}"));
    let quote = "> Bread\n>\n> > Milk\n>\n> Eggs\n";
    assert!(repeats(&reply(quote), &text));
    for other in [
        "> Bread\n>\n> Milk\n>\n> Eggs\n",
        "> Bread\n>\n> > > Milk\n>\n> Eggs\n",
        "> > Bread\n> >\n> > Milk\n>\n> Eggs\n",
    ] {
        assert!(!repeats(&reply(other), &text), "{other}");
    }
}

/// One tells the levels by the room and the lines beside the text.
#[test]
fn quotes_within_the_quote_count_as_they_are_seen() {
    let message = |tag: &str, style: &str| {
        format!("<p>Bread</p><{tag} style=\"{style}\"><p>Milk</p></{tag}><p>Eggs</p>")
    };
    let line = "margin:0;border-left:1px solid";
    for style in ["", "margin:0 0 0 .8ex", "margin:0;padding-left:5px", line] {
        let quote = message("blockquote", style);
        assert!(is_quote_of(&quote, &quote), "{style}");
    }
    for style in [
        "margin:0",
        "margin:0 0 0 1px",
        "margin:0 40px 0 0",
        "margin:0;border-right:1px solid",
        "margin:0;border-left:1px solid white",
        "margin:0;border-left:0 solid",
    ] {
        let quote = message("blockquote", style);
        assert!(!is_quote_of(&quote, &quote), "{style}");
    }
    // At the other side where the lines begin there.
    let turned = |style| format!("<div dir=\"rtl\">{}</div>", message("blockquote", style));
    let right = turned("margin:0;border-right:1px solid");
    assert!(is_quote_of(&right, &right));
    assert!(!is_quote_of(&turned(line), &turned(line)));
    // A line beside any other block looks like a quote.
    let (ruled, plain) = (message("div", line), message("div", ""));
    assert!(is_quote_of(&ruled, &ruled));
    assert!(!is_quote_of(&ruled, &plain));
    assert!(!is_quote_of(&plain, &ruled));
    let unseen = message("div", "border-left:1px solid transparent");
    assert!(is_quote_of(&unseen, &plain));
    // So does one that is set in, where a quote is set in without a line.
    let beside = |quote: &str, eggs: &str| {
        message("blockquote", quote).replace("<p>Eggs", &format!("<p style=\"{eggs}\">Eggs"))
    };
    let earlier = beside("", "margin:0");
    let (near, far) = ("margin-left:4px", "margin-left:40px");
    assert!(!is_quote_of(&beside(near, far), &earlier));
    assert!(!is_quote_of(&beside("", "padding-left:4px"), &earlier));
    assert!(is_quote_of(
        &beside(near, "margin:9px 9px 9px 3px"),
        &earlier
    ));
    assert!(is_quote_of(&beside(near, far), &beside(near, far)));
    // Several that are set in by a little each.
    let by_little = |count: usize| {
        let begin = "<div style=\"margin-left:3px\">".repeat(count);
        let eggs = format!(
            "{begin}<p style=\"margin:0\">Eggs</p>{}",
            "</div>".repeat(count)
        );
        earlier.replace("<p style=\"margin:0\">Eggs</p>", &eggs)
    };
    assert!(is_quote_of(&by_little(1), &earlier));
    assert!(!is_quote_of(&by_little(2), &earlier));
    assert!(!is_quote_of(&earlier, &by_little(14)));
    assert!(is_quote_of(&by_little(14), &by_little(14)));
    // All of the quote set in, or no quote within, is no matter.
    let set_in = format!("<div style=\"{far}\">{earlier}</div>");
    assert!(is_quote_of(&set_in, &earlier));
    assert!(is_quote_of(&message("div", far), &plain));
    // Around the whole quote it is the program's mark, also in another one, as
    // around the quote of a quote.
    let whole = |quoted: &str| format!("<p>Yes</p><div style=\"{line}\">{quoted}</div>");
    assert!(repeats(&whole(&plain), &plain));
    assert!(is_quote_of(
        &whole(&plain).replace("<p>Yes</p>", ""),
        &plain
    ));
}

#[test]
fn a_color_that_the_quote_begins_with_counts_unless_all_has_it() {
    let earlier = "<p>Monday or Tuesday?</p>";
    let begins =
        |style: &str| format!("<p><span style=\"color:{style}\">Monday</span> or Tuesday?</p>");
    assert!(!is_quote_of(&begins("red"), earlier));
    assert!(is_quote_of(&begins("red"), &begins("red")));
    // Too faint to be seen.
    for faint in ["rgba(0,0,0,0.1)", "#f0f0f0"] {
        assert!(!is_quote_of(&begins(faint), &begins(faint)), "{faint}");
    }
    // Black in the one and gray in the other, with a marked word in both.
    let marked = |color: &str| {
        format!(
            "<div style=\"color:{color}\">Monday or <span style=\"color:red\">not</span>?</div>"
        )
    };
    assert!(is_quote_of(&marked("#222"), &marked("black")));
    assert!(!is_quote_of(&marked("navy"), &marked("black")));
}

#[test]
fn sizes_in_parts_of_the_window_keep_the_message_whole() {
    let message = |head: &str, style: &str| {
        format!("{head}<p>Dear Ana,</p><p style=\"{style}\">We pay 100 today.</p>")
    };
    for size in [
        "font-size:3vw",
        "margin-left:2vh",
        "padding:calc(1px + 1vmin)",
    ] {
        let named = message("", size);
        assert!(!is_quote_of(&named, &named), "{size}");
        let sheet = message(&format!("<style>p{{{size}}}</style>"), "");
        let reply = format!("{sheet}<blockquote>{QUESTION}</blockquote>");
        assert!(!repeats(&reply, QUESTION), "{size}");
    }
}

/// Each of these is little, and together they aren't.
#[test]
fn all_of_the_room_is_added_up() {
    let around = |style: &str| format!("<div style=\"{style}\"><p>We pay 100 today.</p></div>");
    for (one, both) in [
        (
            "padding-left:200px",
            "padding-left:200px;border-left:200px solid",
        ),
        (
            "padding-right:200px",
            "padding-right:200px;margin-right:200px",
        ),
    ] {
        assert!(is_quote_of(&around(one), &around(one)), "{one}");
        assert!(!is_quote_of(&around(both), &around(both)), "{both}");
    }
    let table = |spacing: u32| {
        format!(
            "<table style=\"border-spacing:{spacing}px\"><tr><td style=\"padding-left:200px\">\
             Bread</td><td>2</td></tr></table>"
        )
    };
    assert!(is_quote_of(&table(20), &table(20)));
    assert!(!is_quote_of(&table(200), &table(200)));
    // Downwards.
    let below = |lines: usize| format!("<p>We pay 100{}or 200 today.</p>", "<br>".repeat(lines));
    assert!(is_quote_of(&below(5), &below(5)));
    assert!(!is_quote_of(&below(60), &below(60)));
    let blocks = |count: usize| {
        let empty = "<div style=\"padding-top:90px\"></div>".repeat(count);
        format!("<p>We pay 100</p>{empty}<p>or 200 today.</p>")
    };
    assert!(is_quote_of(&blocks(2), &blocks(2)));
    assert!(!is_quote_of(&blocks(9), &blocks(9)));
    let cells = |count: usize| {
        let row = "<tr><td style=\"height:250px\"></td></tr>".repeat(count);
        format!("<p>We pay 100</p><table>{row}<tr><td>or 200 today.</td></tr></table>")
    };
    assert!(is_quote_of(&cells(1), &cells(1)));
    assert!(!is_quote_of(&cells(3), &cells(3)));
    let rows =
        |count| cells(count).replace("<tr><td style=\"height:250px\"", "<tr height=\"250\"><td");
    assert!(is_quote_of(&rows(1), &rows(1)));
    assert!(!is_quote_of(&rows(3), &rows(3)));
    // An empty line is as high as the text in it would be.
    for empty in ["<br>", "<div>&nbsp;</div>", "<div>&#8195;</div>"] {
        let lines = |style: &str| {
            let empty = empty.repeat(6);
            format!("<p>We pay 100</p><div style=\"{style}\">{empty}</div><p>or 200 today.</p>")
        };
        assert!(is_quote_of(&lines(""), &lines("")), "{empty}");
        for high in ["font-size:99px", "font-size:40px;line-height:4"] {
            assert!(!is_quote_of(&lines(high), &lines(high)), "{empty} {high}");
        }
    }
}

/// A font that isn't there shows the same letters as the next one.
#[test]
fn only_fonts_that_are_found_count() {
    let mut none = Fonts(Some(
        crate::renderer::font_context_without_system_fonts().collection,
    ));
    assert_eq!(none.found("Wingdings, Arial, sans-serif"), None);
    // Any can be there.
    let mut unknown = Fonts(None);
    assert_eq!(
        unknown.found("\"Wingdings\", Arial"),
        Some("wingdings".to_owned())
    );
    assert_eq!(unknown.found("Arial, Wingdings"), None);
    let bullets = parley::fontique::Blob::new(std::sync::Arc::new(blitz_dom::BULLET_FONT) as _);
    let mut fonts = crate::renderer::font_context_without_system_fonts().collection;
    fonts.register_fonts(bullets, None);
    let mut one = Fonts(Some(fonts));
    assert_eq!(
        one.found("Wingdings, Bullet, Arial"),
        Some("bullet".to_owned())
    );
    assert_eq!(one.found("Wingdings, sans-serif, Bullet"), None);
}

/// Searches read quotes while the reader lays out what is on the screen.
#[test]
fn quotes_are_read_on_several_threads_beside_the_reader() {
    let marked = QUESTION.replace("Wednesday", "<s style=\"color:red\">Wednesday</s>");
    let height = || {
        let html = format!("<style>p{{margin:9px}}</style>{marked}<ol><li>One</li></ol>");
        let mut document = HtmlDocument::from_html(
            &html,
            DocumentConfig {
                viewport: Some(Viewport::new(700, 700, 1.0, ColorScheme::Light)),
                font_ctx: Some(crate::renderer::font_context_without_system_fonts()),
                ..DocumentConfig::default()
            },
        );
        document.resolve(0.0);
        document.root_element().final_layout().size.height
    };
    let expected = height();
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..3)
            .map(|_| {
                scope.spawn(|| {
                    for _ in 0..20 {
                        assert!(is_quote_of(&marked, &marked));
                        assert!(!is_quote_of(&marked, QUESTION));
                    }
                })
            })
            .collect();
        while threads.iter().any(|thread| !thread.is_finished()) {
            assert_eq!(height(), expected);
        }
    });
}
