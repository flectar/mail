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

fn words(html: &str) -> String {
    let html = flectar_mail_core::mime::sanitize_html(html);
    text::words(&HtmlDocument::from_html(&html, DocumentConfig::default()))
}

/// Whether `reply` ends with `earlier` and shows it as that does.
fn repeats(reply: &str, earlier: &str) -> bool {
    let end = words(earlier);
    let [reply, earlier] = [reply, earlier].map(flectar_mail_core::mime::sanitize_html);
    let read = |appearance| alike(&reply, &earlier, &end, appearance, &AtomicBool::new(false));
    let light = read(light());
    // The colors of the reader change nothing about these.
    assert_eq!(light, read(dark()), "{reply}");
    light
}

/// Whether a reply that quotes `quoted` shows it as `earlier` shows.
fn is_quote_of(quoted: &str, earlier: &str) -> bool {
    let reply = format!("<p>See my marks below</p><blockquote>{quoted}</blockquote>");
    repeats(&reply, earlier)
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
}

/// Programs put what they quote into a table of one cell.
#[test]
fn a_table_of_one_cell_changes_nothing() {
    let earlier = "<p>Hello Ana,</p><p>would Tuesday suit you?</p>";
    let within = format!("<table><tr><td>{earlier}</td></tr></table>");
    assert!(is_quote_of(&within, earlier));
    assert!(is_quote_of(earlier, &within));
    // Two of them stand beside each other, whatever they stand in.
    for row in [
        "<table><tr style=\"display:block\"><td>Bread</td><td>2</td></tr></table>",
        "<table><tr><td><div style=\"display:table-cell\">Bread</div>\
         <div style=\"display:table-cell\">2</div></td></tr></table>",
    ] {
        assert!(!is_quote_of(row, "<p>Bread</p><p>2</p>"), "{row}");
        assert!(is_quote_of(row, row), "{row}");
    }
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
fn a_picture_behind_the_text_keeps_the_message_whole() {
    for style in [
        "background:url(cid:a)",
        "background-image:url(https://example.com/a.png)",
        "background-image:linear-gradient(red,red)",
        "list-style-image:url(cid:a)",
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
        alike(&reply, &earlier, &end, light(), &AtomicBool::new(false))
    };
    assert!(goes_on("<p>Ben</p>"));
    assert!(!goes_on("<div style=\"margin-top:-40px\">Ben</div>"));
}

/// They can stand for the columns of a table.
#[test]
fn rows_of_spaces_keep_the_message_whole() {
    let earlier = "<pre>Bread 2\nMilk 3</pre>";
    assert!(is_quote_of(earlier, earlier));
    for spaces in ["   ", "\t", " &nbsp; "] {
        let other = earlier.replace("Bread ", &format!("Bread{spaces}"));
        assert!(!is_quote_of(&other, earlier), "{spaces:?}");
        assert!(!is_quote_of(&other, &other), "{spaces:?}");
    }
    // Not at the begin of a line, and not where they show as one.
    assert!(is_quote_of("<pre>    Bread 2\nMilk 3</pre>", earlier));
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
        let read = |stopped| {
            alike(
                &reply,
                &earlier,
                &end,
                appearance,
                &AtomicBool::new(stopped),
            )
        };
        assert!(read(false));
        assert!(!read(true));
    }
    // It shows on the sender's page and not on the reader's.
    let page = "background:#181818;color:#fff";
    let shown = format!("<div style=\"{page}\">{earlier}</div>");
    assert!(!is_quote_of(&shown, &earlier));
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

/// Every property that the engine knows counts but for these.
#[test]
fn the_exceptions_are_properties_of_the_engine() {
    let names: Vec<&str> = USUAL.iter().map(|(property, _)| property.name()).collect();
    let usual =
        ComputedValues::initial_values_with_font_override(style_structs::Font::initial_values());
    let harmless: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| is_harmless(name, "0px", &usual) || is_harmless(name, "auto", &usual))
        .collect();
    assert!(harmless.len() < 60, "{harmless:?}");
    for counts in [
        "opacity",
        "transform",
        "float",
        "clip-path",
        "height",
        "order",
    ] {
        assert!(
            names.contains(&counts) && !harmless.contains(&counts),
            "{counts}"
        );
    }
    for unknown in names.iter().filter(|name| is_unknown(name)) {
        assert!(!is_harmless(unknown, "url(a)", &usual), "{unknown}");
    }
    assert_eq!(names.iter().filter(|name| is_unknown(name)).count(), 7);
}
