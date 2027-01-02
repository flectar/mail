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
    let mut shown = Shown::new(shown.clone());
    shown.compare(1, earlier.number(), earlier.clone());
    let mut end = RepeatedEnd::default();
    for found in shown.found {
        *(if found.plain {
            &mut end.text
        } else {
            &mut end.html
        }) = Some(QuotedEnd {
            words: found.end,
            quotes: Quotes::Same,
        });
    }
    end
}

fn words(text: &str) -> String {
    words_of_html(text).unwrap().text
}

/// The part of `shown` that repeats `earlier`, or nothing.
fn repeated(shown: &str, earlier: &str) -> String {
    end_of(&html(shown), &html(earlier))
        .html
        .map(|end| end.words.to_string())
        .unwrap_or_default()
}

/// Whether all of a reply's quote, `quoted`, repeats `earlier`.
fn is_quote_of(quoted: &str, earlier: &str) -> bool {
    let end = repeated(
        &format!("<p>See my marks below</p><blockquote>{quoted}</blockquote>"),
        earlier,
    );
    !end.is_empty() && end == words(quoted)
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

/// Its address tells a picture from another one, and the name of a file sent
/// with the message doesn't.
#[test]
fn a_picture_that_the_message_did_not_have_is_new() {
    let picture = "<img src=\"https://example.com/plan.png\" alt=\"Plan\">";
    let earlier = format!("{QUESTION}{picture}<p>The plan is above.</p>");
    for quoted in [
        earlier.clone(),
        earlier.replace(" alt=\"Plan\"", " width=\"40\""),
        earlier.replace(picture, ""),
    ] {
        assert!(is_quote_of(&quoted, &earlier), "{quoted}");
    }
    for quoted in [
        earlier.replace("plan.png", "other.png"),
        earlier.replace(picture, "<img alt=\"Plan\">"),
        earlier.replace(picture, "<svg><path/></svg>"),
        earlier.replace(picture, &format!("{picture}{picture}")),
        format!("{picture}{}", earlier.replace(picture, "")),
    ] {
        assert!(!is_quote_of(&quoted, &earlier), "{quoted}");
    }
    let named = earlier.replace("https://example.com/plan.png", "cid:a");
    assert!(!is_quote_of(&named, &named));
    // One of the new text's own is no matter.
    let shown = format!("<p>Look {picture}</p><blockquote>{QUESTION}</blockquote>");
    assert_eq!(repeated(&shown, QUESTION), words(QUESTION));
}

/// They show where the picture isn't loaded.
#[test]
fn the_words_of_a_picture_can_be_left_out_and_not_changed() {
    let message = |words: &str| {
        format!("<p>Dear Ana,</p><p><img src=\"https://example.com/a.png\"{words}></p><p>Ben</p>")
    };
    let [none, one, other] = ["", " alt=\"A garden\"", " alt=\"A river\""].map(message);
    for (quoted, earlier, is) in [
        (&none, &none, true),
        (&one, &one, true),
        (&none, &one, true),
        (&one, &none, false),
        (&other, &one, false),
    ] {
        assert_eq!(is_quote_of(quoted, earlier), is, "{quoted}");
    }
}

#[test]
fn the_data_of_a_picture_tells_it_from_others() {
    let message =
        |data: &str| format!("<p>A</p><img src=\"data:image/png;base64,{data}\"><p>B</p>");
    let [one, same, other] =
        ["aGVsbG8=", "aGVsbG8=", "aGVsbG9="].map(|data| without_picture_data(&message(data)));
    assert_eq!(one, same);
    assert_ne!(one, other);
    assert!(
        !one.contains("base64") && one.ends_with("\"><p>B</p>"),
        "{one}"
    );
    assert!(is_quote_of(&one, &same) && !is_quote_of(&other, &one));
    assert_eq!(without_picture_data(QUESTION), QUESTION);
}

/// What mailing lists put below each message.
const FOOTER: &str = "<br>_______________________________________________<br>\
    Tea-lovers mailing list -- <a href=\"mailto:tea-lovers@example.com\">tea-lovers@example.com</a>\
    <br>To unsubscribe send an email to tea-lovers-leave@example.com<br>";

#[test]
fn the_footer_of_a_mailing_list_is_not_new() {
    let older = FOOTER.replace("list --", "list<br>").replace(
        "To unsubscribe send an email to tea-lovers-leave@example.com",
        "https://example.com/mailman/listinfo/tea-lovers",
    );
    for footer in [FOOTER, &older] {
        let with = format!("{QUESTION}{footer}");
        assert!(
            !repeated(
                &format!("<p>Yes</p><blockquote>{with}</blockquote>"),
                QUESTION
            )
            .is_empty()
        );
        assert!(is_quote_of(QUESTION, QUESTION));
        // Within the quote, and where the earlier message has it.
        let nested =
            |footer: &str| format!("<p>Well?</p>{footer}<blockquote>{QUESTION}</blockquote>");
        for (quoted, earlier) in [("", footer), (footer, ""), (footer, footer)] {
            let shown = format!("<p>Yes</p><blockquote>{}</blockquote>", nested(quoted));
            assert!(!repeated(&shown, &nested(earlier)).is_empty(), "{shown}");
        }
    }
    // Some programs leave the signs of a quote in plain text in it.
    let marked = |text: &str| format!("&gt; &gt; {}", text.replace("<br>", "<br>&gt; &gt; "));
    let lines = "Hello Ana,<br>- Tuesday<br>- Wednesday";
    let quote = format!(
        "<blockquote>{}<br>{}</blockquote>",
        marked(lines),
        marked(FOOTER)
    );
    assert!(!repeated(&format!("<p>Yes</p>{quote}"), lines).is_empty());
    // Any other words in it are new.
    for (from, to) in [
        ("Tea-lovers", "Coffee-lovers"),
        ("Tea-lovers", "Tea-lovers who pay"),
        ("mailing", "Thanks, mailing"),
        ("To unsubscribe", "To pay"),
        (
            "tea-lovers-leave@example.com",
            "tea-lovers-leave@example.org",
        ),
        ("tea-lovers-leave@example.com", "ben@example.com"),
        (
            "tea-lovers-leave@example.com",
            "tea-lovers-leave@example.com now",
        ),
        ("_____________________________", "__"),
    ] {
        let footer = FOOTER.replace(from, to);
        let shown = format!("<p>Yes</p><blockquote>{QUESTION}{footer}</blockquote>");
        assert_eq!(repeated(&shown, QUESTION), "", "{footer}");
    }
}

/// A quote can begin and end at any line of what it quotes.
#[test]
fn a_quote_of_some_lines_is_a_quote() {
    let earlier = "<p>Hello Ana,</p><p>Tuesday or Wednesday?</p><p>We meet at nine.</p><p>Ben</p>";
    for (quoted, is) in [
        ("Tuesday or Wednesday?", true),
        ("Tuesday or Wednesday?<br>We meet at nine.", true),
        ("We meet at nine.<br>Ben", true),
        ("or Wednesday?", false),
        ("Tuesday or", false),
        // Not one after the other.
        ("Hello Ana,<br>We meet at nine.", false),
        ("We meet at nine.<br>Tuesday or Wednesday?", false),
    ] {
        let shown = format!("<p>Yes</p><blockquote>{quoted}</blockquote>");
        assert_eq!(!repeated(&shown, earlier).is_empty(), is, "{quoted}");
    }
}

/// Programs make links of addresses, and write the address of a link behind
/// its words.
#[test]
fn addresses_count_only_where_the_message_did_not_have_them() {
    let link = "<a href=\"https://example.com/list/\">the list</a>";
    let message = |value: &str| format!("<p>Dear Ana,</p><p>See {value} today.</p>");
    for quoted in [
        "the list",
        "the list &lt;https://example.com/list&gt;",
        "the list&lt;https://example.com/list/&gt;",
        "the list &lt;https://urldefense.com/v3/__https://example.com/list__;!!a$&gt;",
        "the list [https://example.com/list]",
    ] {
        assert!(is_quote_of(&message(quoted), &message(link)), "{quoted}");
    }
    for quoted in [
        "the list &lt;https://example.org/list&gt;",
        "the list &lt;ben@example.com&gt;",
        "the list www.example.com",
        "https://example.com/list",
    ] {
        assert!(!is_quote_of(&message(quoted), &message(link)), "{quoted}");
    }
    // The last sign of one is its own.
    let page = "https://example.com/list";
    for sign in ["_", "-", "*", "|"] {
        let (one, other) = (message(page), message(&format!("{page}{sign}")));
        assert!(is_quote_of(&other, &other), "{sign}");
        assert!(!is_quote_of(&one, &other), "{sign}");
        assert!(!is_quote_of(&other, &one), "{sign}");
    }
    for written in [
        "*https://example.com/list*",
        "_https://example.com/list_",
        "„https://example.com/list“",
    ] {
        assert!(is_quote_of(&message(written), &message(page)), "{written}");
    }
    // An arrow beside one is none of the signs that programs put there.
    for address in [page, "ben@example.com"] {
        let earlier = message(address);
        let text = |value: &str| {
            let text = format!("Yes\n\n> Dear Ana,\n>\n> See {value} today.\n");
            end_of(&plain(&text), &html(&earlier)).text.is_some()
        };
        for same in [address.to_owned(), format!("<{address}>")] {
            assert!(is_quote_of(&message(&same.replace('<', "&lt;")), &earlier));
            assert!(text(&same), "{same}");
        }
        for arrow in ["<--", "<-"] {
            let answered = format!("{address}{arrow}");
            let shown = message(&answered.replace('<', "&lt;"));
            assert!(!is_quote_of(&shown, &earlier), "{answered}");
            assert!(!text(&answered), "{answered}");
        }
        let answered = format!("-->{address}");
        assert!(!is_quote_of(&message(&answered), &earlier), "{answered}");
        assert!(!text(&answered), "{answered}");
    }
    let ends = |sign: &str| message(&format!("*{page}{sign}*"));
    assert!(is_quote_of(&ends("_"), &message(&format!("{page}_"))));
    let (one, other) = (message("ben@example.com"), message("ana@example.com"));
    assert!(is_quote_of(&one, &one) && !is_quote_of(&other, &one));
    // Each has to stand where it stood.
    let pay = |to: &str, not: &str| message(&format!("to {to} and not {not}"));
    let named = |to: &str| format!("<a href=\"https://example.com/{to}\">{to}</a>");
    let added = |to: &str, shown: &str| format!("{to} &lt;https://example.com/{shown}&gt;");
    let earlier = pay(&named("a"), &named("b"));
    assert!(is_quote_of(
        &pay(&added("a", "a"), &added("b", "b")),
        &earlier
    ));
    assert!(!is_quote_of(
        &pay(&added("a", "b"), &added("b", "a")),
        &earlier
    ));
    let earlier = pay("ana@example.com", "ben@example.com");
    assert!(!is_quote_of(
        &pay("ben@example.com", "ana@example.com"),
        &earlier
    ));
    assert!(!is_quote_of(&message("to and not"), &earlier));
    let written =
        plain("Yes\n\n> Dear Ana,\n>\n> See the list <https://example.com/list/>\n> today.\n");
    assert!(end_of(&written, &html(&message(link))).text.is_some());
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
        ("Yes", "Yes 👍"),
        ("Yes", "Yes ?"),
        ("1.5", "15"),
        ("10:30", "1030"),
        ("5", "5%"),
        ("5", "&lt;5"),
        ("a+b", "ab"),
        ("a|b", "ab"),
        ("5", "&gt; 5"),
        ("1 23", "12 3"),
        ("1 000", "1000"),
        ("x&lt;5", "x&gt;5"),
        ("re-sent", "resent"),
        ("$500", "-$500"),
        ("€500", "-€500"),
        ("£5", "-£5"),
        (".5", "-.5"),
        ("&gt;=5", "&lt;=5"),
        ("n &gt;= 3", "n &lt;= 3"),
        ("=&gt;", "="),
        ("-=", "*="),
        ("&lt;$500", "&gt;$500"),
        ("$500", "&lt;$500"),
        ("x &lt;y", "x &gt;y"),
        ("6\"", "6'"),
        ("6", "6\""),
        ("6", "6'"),
        ("100", "100-"),
        ("A", "A-"),
        ("A", "A'"),
        ("km", "/km"),
        ("**p", "p"),
        ("p", "*p"),
        ("5", "5*"),
        ("$5", "$5\""),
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
fn what_programs_change_in_a_quote_is_the_same() {
    for (before, after) in [
        ("It's \"fine\" - really...", "It’s “fine” – really…"),
        ("It is *fine*, really", "It is „fine“, really"),
        ("one two three", "one\n   two&nbsp;three"),
        ("soft hyphens", "soft hy\u{ad}phens\u{200b}\u{feff}"),
        ("It is \"6\" or \"B\"", "It is „6“ or „B“"),
        ("*bold words* and _both_", "bold words and both"),
        ("**bold<br>words** here", "bold<br>words here"),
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

/// Not every program writes the sign before an item, and before a number it
/// can be a minus.
#[test]
fn a_sign_before_an_item_is_not_new_and_a_minus_is() {
    let message = |line: &str| format!("<p>The balance</p><p>{line}</p>");
    // Written together, it is one at the start of a line only.
    for (line, is) in [("•rent", true), ("the ·rent", false), ("•500", false)] {
        let without = line.replace(['•', '·'], "");
        for (one, other) in [(line, &*without), (&*without, line)] {
            assert_eq!(is_quote_of(&message(one), &message(other)), is, "{one}");
        }
    }
    for (line, without, is) in [("- rent", "rent", true), ("- 500", "500", false)] {
        assert_eq!(is_quote_of(&message(without), &message(line)), is, "{line}");
        assert!(!is_quote_of(&message(line), &message(without)), "{line}");
    }
}

/// An answer in a paragraph stands in front of a sentence, or between two.
#[test]
fn a_short_answer_in_a_paragraph_keeps_the_quote_open() {
    let shown = |quoted: &str| {
        let text = format!("See below\n\nAm 23.12.2026 um 10:05 schrieb Ben:\n> {quoted}\n");
        [quoting(&format!("<p>{quoted}</p>")), plain(&text)]
    };
    let cases: [(&str, &[&str], &[&str]); 12] = [
        (
            "Can you come at five? We meet at the station.",
            &[
                "Can you come at five? Yes We meet at the station.",
                "Yes. Can you come at five? We meet at the station.",
                "Can you come at six? Yes We meet at the station.",
                // Signs are answers, too.
                "Can you come at five? We meet at the station. <--",
                "Can you come at five? We meet at the station. ->",
                "Can you come at five? We meet at the station. -",
                "Can you come at five? We meet at the station. -_-",
                "Can you come at five? - We meet at the station.",
                "Can you come at five? -> We meet at the station.",
                "Can you come at five?👍 We meet at the station.",
                "Can you come at five?👩🏽‍💻 We meet at the station.",
                "Can you come at five?❤️ We meet at the station.",
                "Can you come at five?🇩🇪 We meet at the station.",
                "Can you come at five?+1 We meet at the station.",
                "Can you come at five?:-) We meet at the station.",
                "Can you come at five?;-) We meet at the station.",
                "Can you come at five?(yes) We meet at the station.",
                "Can you come at five?-> We meet at the station.",
                "Can you come at five?-Yes We meet at the station.",
            ],
            &[
                "Can you come at six? We meet at the station.",
                "Could you come at five? We meet at the station.",
                "Can you come at five? They meet at the station.",
                "Can you come at five? We meet at the old station.",
                "Can you come at five? We meet at the station. <",
                "Can you come at five? ) We meet at the station.",
            ],
        ),
        (
            "क्या आप पाँच बजे आएँगे? हम स्टेशन पर मिलते हैं। फिर हम चलते हैं।",
            &[
                "क्या आप पाँच बजे आएँगे? हाँ हम स्टेशन पर मिलते हैं। फिर हम चलते हैं।",
                "क्या आप पाँच बजे आएँगे? हम स्टेशन पर मिलते हैं। ठीक फिर हम चलते हैं।",
                "हाँ। क्या आप पाँच बजे आएँगे? हम स्टेशन पर मिलते हैं। फिर हम चलते हैं।",
            ],
            &[
                "क्या आप छह बजे आएँगे? हम स्टेशन पर मिलते हैं। फिर हम चलते हैं।",
                "क्या आप पाँच बजे आएँगे? हम स्टेशन पर मिलेंगे हैं। फिर हम चलते हैं।",
                "क्या आप पाँच बजे आएँगे? हम स्टेशन पर मिलते हैं। तब हम चलते हैं।",
                "क्या आप पाँच बजे आएँगे? हम नए स्टेशन पर मिलते हैं। फिर हम चलते हैं।",
            ],
        ),
        // An address that both have says nothing about what was replaced.
        (
            "Here is the plan: https://example.com/plan",
            &["Here is the plan: https://example.com/plan Thanks"],
            &[
                "Here is the draft: https://example.com/plan",
                "Here is the plan: (https://example.org/plan)",
            ],
        ),
        (
            "The plan is at https://example.com/plan. We meet at the station.",
            &[
                "The plan is at https://example.com/plan. Yes We meet at the station.",
                "The plan is at https://example.com/plan. I agree We meet at the station.",
            ],
            &[
                "The plan is at https://example.com/plan. They meet at the station.",
                "The plan is at https://example.com/draft. We meet at the station.",
            ],
        ),
        // The answer begins like the sentence behind it.
        (
            "Can you come at five? I will wait at the station.",
            &[
                "Can you come at five? I can I will wait at the station.",
                "Can you come at five? I think I will wait at the station.",
            ],
            &["Can you come at five? I will will wait at the station."],
        ),
        (
            "Can you come at five? - We meet at the station.",
            &["Can you come at five? - yes We meet at the station."],
            &["Can you come at five? - They meet at the station."],
        ),
        (
            "We can meet at five",
            &[
                "We can meet at five👍",
                "We can meet at five👍🏽",
                "We can meet at five👩🏽‍💻",
                "We can meet at five❤️",
                "We can meet at five🇩🇪",
                "We can meet at five→",
            ],
            &["We can meet at six"],
        ),
        // The message has such a sign itself.
        (
            "Can you come at five? 😊 We meet at the station.",
            &[
                "Can you come at five? 😊 Yes We meet at the station.",
                "Can you come at five? 😊Yes We meet at the station.",
                "Can you come at five? 😊👍 We meet at the station.",
            ],
            &[
                "Can you come at five? 😢 We meet at the station.",
                "Can you come at five? 😊 They meet at the station.",
            ],
        ),
        (
            "Can you come at five? :) We meet at the station.",
            &["Can you come at five? :) Yes We meet at the station."],
            &["Can you come at five? :( We meet at the station."],
        ),
        // Someone left out the space.
        (
            "We meet at the station. Can you come at five?",
            &[
                "We meet at the station. Can you come at five?Yes",
                "We meet at the station.Fine Can you come at five?",
            ],
            &["We meet at the station.Could you come at five?"],
        ),
        (
            "How many chairs do we need? We meet at the station.",
            &[
                "How many chairs do we need?3 We meet at the station.",
                "How many chairs do we need?yes We meet at the station.",
            ],
            &["How many chairs do we need?They meet at the station."],
        ),
        // Without a space behind a sentence.
        (
            "你五点能来吗？我们在车站见面。然后一起走。",
            &[
                "你五点能来吗？可以。我们在车站见面。然后一起走。",
                "可以。你五点能来吗？我们在车站见面。然后一起走。",
                "你五点能来吗？我们在车站见面。好的。然后一起走。",
            ],
            &[
                "你六点能来吗？我们在车站见面。然后一起走。",
                "你五点能来吗？我们在学校见面。然后一起走。",
                "你五点能来吗？我们在车站见面。然后一起去。",
                "你五点能来吗？我们在老车站见面。然后一起走。",
            ],
        ),
    ];
    for (earlier, answered, changed) in cases {
        let message = format!("<p>{earlier}</p>");
        for answered in answered {
            for shown in shown(answered) {
                assert_eq!(quotes(&shown, &[&message]), None, "{answered}");
            }
        }
        for changed in changed {
            for shown in shown(changed) {
                let kind = quotes(&shown, &[&message]).map(|(_, kind)| kind);
                assert_eq!(kind, Some(Quotes::Changed), "{changed}");
            }
        }
        for shown in shown(earlier) {
            assert_eq!(quotes(&shown, &[&message]), None);
        }
    }
}

/// Where a sign without a space behind it ends no sentence, both sides have it
/// alike, and another word there is a change.
#[test]
fn signs_within_a_word_are_the_same_on_both_sides() {
    let message = |word: &str| format!("<p>We agreed on this: {word} is fine for all.</p>");
    for (word, other) in [
        ("example.com/list?page=2", "example.com/list?page=3"),
        (
            "https://example.com/list?page=2",
            "https://example.com/list?page=3",
        ),
        (
            "https://example.com/Plan.Final",
            "https://example.com/Plan.Draft",
        ),
        ("plan.Final.pdf", "plan.Draft.pdf"),
        ("e.V.", "a.V."),
        ("z.B.", "z.T."),
        ("3.5", "3.6"),
        ("v1.2", "v1.3"),
        ("Node.Js", "Next.Js"),
        ("five?+1", "five?+2"),
        ("five?:(soon)", "five?:(later)"),
        ("five?(6)", "five?(7)"),
        ("five?👍", "five?👎"),
        ("five👍🏽", "five👍🏿"),
        ("five👍🏽", "five👍"),
        ("five👩‍💻", "five👩"),
        ("five❤️", "five💔"),
        ("five🇩🇪", "five🇩🇰"),
        ("five→", "five←"),
    ] {
        assert!(is_quote_of(&message(word), &message(word)), "{word}");
        assert!(!is_quote_of(&message(other), &message(word)), "{word}");
        let kind = quotes(&quoting(&message(other)), &[&message(word)]);
        assert_eq!(kind.map(|(_, kind)| kind), Some(Quotes::Changed), "{word}");
    }
}

/// A picture is one word with its color, joined parts or second letter, and
/// the signs behind it belong to it. A space before one makes no difference.
#[test]
fn a_picture_is_one_word() {
    let count = |text: &str| same::words_in(&words_of_text(text), &mut 0).len();
    for (text, words) in [
        ("five👍", 2),
        ("five👍🏽Yes", 3),
        ("five👩🏽‍💻👍", 3),
        ("five❤️", 2),
        ("five🇩🇪🇫🇷", 3),
        ("five👋,", 2),
        ("five?+", 2),
        ("five→", 2),
        ("five■", 2),
        ("━━━━━━━━━━", 1),
        ("┌──┐", 1),
        ("3️⃣", 1),
    ] {
        assert_eq!(count(text), words, "{text}");
    }
    let message = |word: &str| format!("<p>We agreed on this: {word} is fine for all.</p>");
    for (word, other) in [("five👍", "five 👍"), ("five?+1", "five? +1")] {
        assert!(is_quote_of(&message(word), &message(other)), "{word}");
    }
    for sign in ["+", ":", "(", "👍"] {
        let (one, other) = (message("five?"), message(&format!("five?{sign}")));
        assert!(!is_quote_of(&one, &other), "{sign}");
        assert!(!is_quote_of(&other, &one), "{sign}");
    }
}

/// The address of a link can stand in the message, in the quote or in both.
#[test]
fn an_answer_behind_a_link_keeps_the_quote_open() {
    let page = "https://example.com/plan";
    let message = format!("<p>Here is <a href=\"{page}\">the plan</a> for all of us.</p>");
    let shown = |quoted: &str| {
        plain(&format!(
            "See below\n\nAm 23.12.2026 um 10:05 schrieb Ben:\n> {quoted}\n"
        ))
    };
    let kind = |quoted: &str| quotes(&shown(quoted), &[&message]).map(|(_, kind)| kind);
    assert_eq!(
        kind(&format!("Here is the plan <{page}> Thanks for all of us.")),
        None
    );
    assert_eq!(
        kind(&format!("Here is the plan <{page}>Thanks for all of us.")),
        None
    );
    let changed = format!("Here is the draft <{page}> for all of us.");
    assert_eq!(kind(&changed), Some(Quotes::Changed));
}

/// However many signs stand in a row or in front of a word, each is looked at
/// a few times only.
#[test]
fn long_rows_of_signs_take_few_steps() {
    const MANY: usize = 5_000;
    for (text, count) in [
        (format!("We {}may", "\"".repeat(MANY)), MANY),
        (format!("We may{}not", "\"".repeat(MANY)), MANY),
        (format!("We 5{}", "\"".repeat(MANY)), MANY),
        (
            format!("We {}5{}", "\"*".repeat(MANY), "'_".repeat(MANY)),
            4 * MANY,
        ),
        (
            format!("We {}{}", ",".repeat(MANY), "5\",".repeat(MANY)),
            4 * MANY,
        ),
    ] {
        let mut steps = 0;
        let read = words_of_text(&text);
        let words = same::words_in(&read, &mut steps);
        assert!(steps <= 40 * count, "{steps} steps for {count} signs");
        // All of a long row counts.
        assert!(!words.is_empty());
    }
    let row = "\"".repeat(9);
    let message = |value: &str| format!("<p>We agreed on this: {value} is fine.</p>");
    assert!(!is_quote_of(
        &message(&format!("{row}may")),
        &message("may")
    ));
    assert!(is_quote_of(&message("\"\"may\"\""), &message("may")));
}

/// Every pair of short texts of these words, signs and addresses is the same
/// only where nothing but what programs write otherwise tells them apart.
#[test]
fn only_what_programs_write_otherwise_is_the_same() {
    // Each with what is left of it.
    let pieces = [
        ("may", "may"),
        ("\"may\"", "may"),
        ("*may*", "may"),
        ("may-", "may-"),
        ("5", "5"),
        ("-5", "-5"),
        ("5-", "5-"),
        ("$5", "$5"),
        ("-$5", "-$5"),
        ("<5", "<5"),
        (">5", ">5"),
        (">=5", ">=5"),
        ("<=5", "<=5"),
        ("5\"", "5\""),
        ("5'", "5'"),
        ("-", "-"),
        ("ben@example.com", "ben@example.com"),
        ("<ben@example.com>", "ben@example.com"),
        ("ana@example.com", "ana@example.com"),
    ];
    let ones = pieces.iter().map(|&piece| vec![piece]);
    let twos = pieces
        .iter()
        .flat_map(|&one| pieces.iter().map(move |&two| vec![one, two]));
    let texts: Vec<_> = std::iter::once(Vec::new())
        .chain(ones)
        .chain(twos)
        .map(|pieces| {
            let written: Vec<&str> = pieces.iter().map(|&(written, _)| written).collect();
            let mut left: Vec<&str> = pieces.iter().map(|&(_, left)| left).collect();
            // One right behind itself is written as a link's address.
            left.dedup_by(|one, two| one == two && one.contains('@'));
            (words_of_text(&format!("We {}", written.join(" "))), left)
        })
        .collect();
    let texts: Vec<_> = texts
        .iter()
        .map(|(text, left)| (text, same::words(text), left))
        .collect();
    for (one, own, left) in &texts {
        for (other, others, left_there) in &texts {
            let (own, others) = (same::Words::new(one, own), same::Words::new(other, others));
            let same = same::same_words(&own, 0, &others, &mut 0, |_, _| true);
            assert_eq!(
                same.is_some(),
                left == left_there,
                "{} and {}",
                one.text,
                other.text
            );
        }
    }
}

#[test]
fn signs_that_change_what_is_said_are_new() {
    let message = |value: &str| format!("<p>Dear Ana,</p><p>{value}</p><p>Ben</p>");
    for (before, after) in [
        ("You agreed.", "You agreed?"),
        ("You agreed", "You agreed!"),
        ("We agree on it (not all).", "We agree on it, not all."),
        ("Let's eat, Ana", "Let's eat Ana"),
    ] {
        for (one, other) in [(before, after), (after, before)] {
            assert!(!is_quote_of(&message(one), &message(other)), "{one}");
        }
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

/// There is a decision on everything that the cleaning of a message lets
/// through. The app's comparison (`renderer/quotes/reading.rs`) follows it.
#[test]
fn every_element_and_attribute_that_is_let_through_is_decided_on() {
    // The engine turns them into styles, whose final values are compared.
    const STYLES: [&str; 27] = [
        "style",
        "class",
        "id",
        "lang",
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
        "align",
        "valign",
        "nowrap",
        "clear",
        "noshade",
        "hspace",
        "vspace",
        "leftmargin",
        "topmargin",
        "marginwidth",
        "marginheight",
    ];
    // Compared by themselves, and "type" both ways.
    const COMPARED: [&str; 10] = [
        "colspan", "rowspan", "span", "start", "reversed", "value", "type", "open", "name", "href",
    ];
    // Of pictures, which their address tells apart.
    const PICTURES: [&str; 2] = ["src", "alt"];
    // They say something about the text, and don't show. The engine doesn't
    // read the last four.
    const HARMLESS: [&str; 13] = [
        "title", "hreflang", "cite", "datetime", "summary", "headers", "scope", "content", "rel",
        "char", "charoff", "frame", "rules",
    ];
    let cleaner = &*crate::mime::BODY_SANITIZER;
    for name in cleaner.clone_tags() {
        let kinds = [
            is_hidden(name),
            is_picture(name),
            is_inline(name) && !is_picture(name),
        ];
        let decided = kinds.into_iter().filter(|&is| is).count() + usize::from(is_block(name));
        assert_eq!(decided, 1, "<{name}>");
    }
    let of_elements = cleaner.clone_tag_attributes();
    let attributes = of_elements.values().flatten().copied();
    for name in attributes.chain(cleaner.clone_generic_attributes()) {
        let lists: [&[&str]; 4] = [&STYLES, &COMPARED, &PICTURES, &HARMLESS];
        let decided = lists.iter().filter(|list| list.contains(&name)).count();
        assert_eq!(decided, 1, "{name}");
    }
    assert!(cleaner.clone_generic_attribute_prefixes().is_none());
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

/// What programs write above a quote that they mark by no element of its own.
const HEADER: &str = "<div>From: Ben Hill &lt;ben@example.com&gt;</div><div>Date: Tue, Dec 1, 2026</div>\
    <div>To: Ana</div><div>Subject: Tuesday</div><div><br></div>";

fn below_a_title(title: &str, quoted: &str) -> String {
    format!("<div>Tuesday!</div><div>{title}</div>{HEADER}{quoted}")
}

fn beside_a_line(top: &str, quoted: &str) -> String {
    format!(
        "<div><p>Tuesday!</p><div style=\"margin:10px; border-left:2px solid #C3D9E5\">\
         <div>{top}</div><div>{quoted}</div></div></div>"
    )
}

#[test]
fn a_header_below_a_title_or_beside_a_line_begins_a_quote() {
    for title in [
        "-------- Original message --------",
        "------------------&nbsp;Original&nbsp;------------------",
        "------------------ 原始邮件 ------------------",
        "---------- Ursprüngliche Nachricht ----------",
    ] {
        let shown = below_a_title(title, QUESTION);
        assert_eq!(repeated(&shown, QUESTION), words(QUESTION), "{title}");
        // The answer to that repeats it with its header.
        let again = below_a_title(title, &shown);
        assert_eq!(repeated(&again, &shown), words(&shown), "{title}");
    }
    for top in [
        HEADER,
        "Sent: Tuesday<br>From: Ben<br>To: Ana<br>Subject: Tuesday",
    ] {
        let shown = beside_a_line(top, QUESTION);
        assert_eq!(repeated(&shown, QUESTION), words(QUESTION), "{top}");
    }
}

#[test]
fn a_title_or_a_line_alone_begins_no_quote() {
    let title = "-------- Original message --------";
    for shown in [
        // No title, no header, a header of two lines, and other lines in it.
        format!("<p>Tuesday!</p>{HEADER}{QUESTION}"),
        format!("<p>Tuesday!</p><div>{title}</div>{QUESTION}"),
        format!("<p>Tuesday!</p><div>{title}</div><p>From: Ben</p><p>To: Ana</p>{QUESTION}"),
        format!(
            "<p>Tuesday!</p><div>{title}</div><p>From: Ben</p><p>To: Ana</p><p>Yes</p>\
             <p>Subject: Tuesday</p>{QUESTION}"
        ),
        beside_a_line("Hi", QUESTION),
        // What stands below the block with the line isn't quoted.
        format!("{}<p>See you</p>", beside_a_line(HEADER, QUESTION)),
        beside_a_line(HEADER, "").replace("</div></div></div>", "</div></div>")
            + QUESTION
            + "</div>",
        // A title in any other words can stand above a forward.
        below_a_title("---------- Weitergeleitet ----------", QUESTION),
        below_a_title("---------- Forwarded message ----------", QUESTION),
        below_a_title("---------- Original an alle ----------", "")
            + "<div>---------- Weitergeleitet ----------</div>"
            + HEADER
            + QUESTION,
    ] {
        assert_eq!(repeated(&shown, QUESTION), "", "{shown}");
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
        end_of(&shown, &earlier)
            .text
            .map(|end| end.words)
            .as_deref(),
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

/// What the quote that all of `shown` ends with is to these messages, if it
/// can fold and doesn't just repeat one.
fn quotes(shown: &Body, earlier: &[&str]) -> Option<(String, Quotes)> {
    let mut shown = Shown::new(shown.clone());
    for (id, message) in (1..).zip(earlier) {
        shown.compare(id, 0, html(message));
    }
    let others = OtherMessages {
        thread_id: 1,
        message: 1,
        number: 1,
    };
    let quoted = shown.finish(Some(others));
    let (_, end) = quoted.others.into_iter().next()?;
    assert_eq!(quoted.missing_in.is_some(), end.quotes == Quotes::NotHere);
    Some((end.words.to_string(), end.quotes))
}

const ATTRIBUTION: &str = "<div>On Wed, Dec 23, 2026 at 10:05, Ben wrote:</div>";
const OTHER: &str = "<p>The garden needs water every second evening in July.</p><p>Mia</p>";

fn quoting(quoted: &str) -> Body {
    html(&format!(
        "<p>See my marks below</p><div class=\"gmail_quote\">{ATTRIBUTION}\
         <blockquote>{quoted}</blockquote></div>"
    ))
}

#[test]
fn a_quote_with_changes_is_known() {
    for changed in [
        QUESTION.replace("Wednesday", "Thursday"),
        QUESTION.replace("the station", "station"),
        QUESTION.replace("walk", "walk (or run)"),
        QUESTION.replace("suit you?", "suit you 👋?"),
        // What programs write above a message.
        format!(
            "<p>---- Original message ----</p>{HEADER}{}",
            QUESTION.replace("Wednesday", "Thursday")
        ),
        format!("{ATTRIBUTION}{}", QUESTION.replace("Wednesday", "Thursday")),
        QUESTION.replace(
            "the station",
            "<a href=\"https://example.com\">https://example.com</a>",
        ),
    ] {
        assert_eq!(
            quotes(&quoting(&changed), &[OTHER, QUESTION]),
            Some((words(&changed), Quotes::Changed)),
            "{changed}"
        );
    }
    // Above the message in the same mark, it stays on the screen.
    let headed = html(&format!(
        "<p>Yes</p><blockquote>{ATTRIBUTION}{QUESTION}</blockquote>"
    ));
    assert_eq!(quotes(&headed, &[QUESTION]), None);
    assert_eq!(
        end_of(&headed, &html(QUESTION))
            .html
            .unwrap()
            .words
            .as_ref(),
        words(QUESTION)
    );
    // One that repeats a message is no other.
    assert_eq!(quotes(&quoting(QUESTION), &[QUESTION]), None);
    let changed = QUESTION.replace("Wednesday", "Thursday");
    assert_eq!(quotes(&quoting(QUESTION), &[&changed, QUESTION]), None);
}

/// Someone can have written them.
#[test]
fn new_lines_in_a_quote_keep_it_open() {
    let last = "<p>Ben</p>";
    for changed in [
        QUESTION.replace(last, "<p>Yes, Tuesday.</p><p>Ben</p>"),
        QUESTION.replace(last, "<p>Ben</p><p>Fine</p>"),
        QUESTION.replace(last, "<p>Ben</p><p>?</p>"),
        QUESTION.replace(last, "<p>-</p><p>Ben</p>"),
        QUESTION.replace(last, "<p>Ben</p><p>-_-</p>"),
        QUESTION.replace(last, "<p>Ben</p><p><img src=\"cid:a\"></p>"),
        QUESTION.replace("suit you?", "suit you? I can come on Tuesday only"),
        // A short one behind a line, and one above the message.
        QUESTION.replace("from there.", "from there. Yes, gladly"),
        QUESTION.replace("Hello Ana,", "Hello Ana, yes"),
        // In front of a sentence, or between two.
        QUESTION.replace("suit you?", "suit you? <b>Yes</b>"),
        QUESTION.replace("would <b>", "Yes. would <b>"),
        QUESTION.replace("suit you? We", "suit me? Yes. We"),
        QUESTION.replace("Hello Ana,", "Hello Ana 👋,"),
        format!("<p>Yes</p>{QUESTION}"),
        format!("<p>Caution, this mail came from outside.</p>{QUESTION}"),
        format!("<p>Note: yes</p>{QUESTION}"),
        QUESTION.replace(last, "<p>Ben</p><p>https://example.com/a</p>"),
        // Most of it is new, and the question is here.
        QUESTION.replace(
            last,
            &format!("{last}{}", "<p>We talked about this.</p>".repeat(20)),
        ),
    ] {
        assert_eq!(quotes(&quoting(&changed), &[QUESTION]), None, "{changed}");
    }
    // In plain text each line is one as it is written.
    let text = |lines: &str| {
        plain(&format!(
            "See below\n\nAm 23.12.2026 um 10:05 schrieb Ben:\n{lines}"
        ))
    };
    let earlier = "<p>Can you come at five on Tuesday?</p><p>We meet at the station.</p>";
    let quoted = "> Can you come at five on Tuesday?\n> We meet at the station.\n";
    let changed = quoted.replace("five", "six");
    let words = "Can you come at six on Tuesday? We meet at the station.".to_owned();
    assert_eq!(
        quotes(&text(&changed), &[earlier]),
        Some((words, Quotes::Changed))
    );
    // A sign before an item, or a rule, is none.
    for changed in ["> - We meet", "> ---\n> We meet"] {
        let changed = quoted.replace("> We meet", changed);
        let kind = quotes(&text(&changed), &[earlier]).map(|(_, kind)| kind);
        assert_eq!(kind, Some(Quotes::Changed), "{changed}");
    }
    for answered in [
        quoted.replace("Tuesday?\n", "Tuesday?\n> Yes\n"),
        quoted.replace(" on Tuesday", "\n> Yes\n> on Tuesday"),
        quoted.replace("Tuesday?\n", "Tuesday?\n> -\n"),
        quoted.replace("station.\n", "station.\n> *\n"),
        quoted.replace("Tuesday?\n", "Tuesday? Yes\n"),
        quoted.replace("station.\n", "station. Fine\n"),
        quoted.replace("> Can", "> Yes. Can"),
    ] {
        assert_eq!(quotes(&text(&answered), &[earlier]), None, "{answered}");
    }
}

#[test]
fn a_quote_of_no_message_here_is_known() {
    let missing = Some((words(QUESTION), Quotes::NotHere));
    for earlier in [&[][..], &[OTHER], &[OTHER, "<p>Yes, Tuesday.</p>"]] {
        assert_eq!(quotes(&quoting(QUESTION), earlier), missing);
    }
    let text = plain("Yes\n\nAm 23.12.2026 um 10:05 schrieb Ben:\n> Passt dir Dienstag?\n> Ben\n");
    let missing = Some(("Passt dir Dienstag? Ben".to_owned(), Quotes::NotHere));
    assert_eq!(quotes(&text, &[OTHER]), missing);
    // Nothing says that it is an answer, or it can be passed on.
    let quote = |above: &str, quoted: &str| {
        html(&format!(
            "<p>Hi</p>{above}<blockquote>{quoted}</blockquote>"
        ))
    };
    assert_eq!(quotes(&quote("", QUESTION), &[OTHER]), None);
    let headed = format!("{HEADER}{QUESTION}");
    assert_eq!(quotes(&quote(ATTRIBUTION, &headed), &[OTHER]), None);
    let title = "<p>---------- Weitergeleitet ----------:</p>";
    assert_eq!(quotes(&quote(title, QUESTION), &[OTHER]), None);
    // So do words that look other than the rest.
    let marked = |words: &str| QUESTION.replace("<b>Tuesday</b>", words);
    for (words, is_open) in [
        ("<b>Tuesday</b>", false),
        ("<span style=\"color:black\">Tuesday</span>", false),
        (
            "<a style=\"color:#1155cc\" href=\"https://example.com\">Tuesday</a>",
            false,
        ),
        ("<span style=\"color: rgb(200, 0, 0)\">Tuesday</span>", true),
        ("<font color=\"#c00000\">Tuesday</font>", true),
        ("<font color=\"red\">Tuesday</font>", true),
        (
            "<span style=\"background-color:#ffff00\">Tuesday</span>",
            true,
        ),
        ("<mark>Tuesday</mark>", true),
    ] {
        let quoted = quotes(&quoting(&marked(words)), &[OTHER]);
        assert_eq!(quoted.is_none(), is_open, "{words}");
    }
    let blue = format!("<div style=\"color:#1f497d\">{QUESTION}</div>");
    assert!(quotes(&quoting(&blue), &[OTHER]).is_some());
    // The answer can stand in it.
    let answered = format!("{QUESTION}<p>Yes, Tuesday.</p>");
    for shown in [
        format!("{ATTRIBUTION}<blockquote>{answered}</blockquote>"),
        format!("<blockquote>{ATTRIBUTION}{answered}</blockquote>"),
        format!(
            "<p>Hi</p><div id=\"mail-editor-reference-message-container\">\
             {ATTRIBUTION}{answered}</div>"
        ),
    ] {
        assert_eq!(quotes(&html(&shown), &[OTHER]), None, "{shown}");
        assert_eq!(quotes(&html(&shown), &[QUESTION]), None, "{shown}");
    }
}

#[test]
fn a_quote_with_text_beside_it_stays_open() {
    let changed = QUESTION.replace("Wednesday", "Thursday");
    for shown in [
        format!("<p>Yes</p>{ATTRIBUTION}<blockquote>{changed}</blockquote><p>See you</p>"),
        format!(
            "<p>Yes</p><div class=\"gmail_quote\">{ATTRIBUTION}<blockquote>{changed}</blockquote>\
             <p>See you</p></div>"
        ),
        format!(
            "<p>Yes</p>{ATTRIBUTION}<blockquote><p>Hello</p></blockquote><p>Hi</p>\
             <blockquote>{changed}</blockquote>"
        ),
        // Only a header stands above it, and no mark holds it.
        format!("<p>Yes</p><div id=\"divRplyFwdMsg\">From: Ben</div>{changed}"),
        format!(
            "<p>Yes</p><div class=\"moz-forward-container\"><blockquote>{changed}</blockquote></div>"
        ),
    ] {
        assert_eq!(quotes(&html(&shown), &[QUESTION]), None, "{shown}");
        assert_eq!(quotes(&html(&shown), &[OTHER]), None, "{shown}");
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

    fn earlier(&self) -> EarlierMessages {
        let reply = self.reply();
        earlier_messages(&self.conn, reply.0, self.second, reply.1, &reply.2).unwrap()
    }

    /// The bodies compared with the second message's, the first one first.
    fn compared(&self) -> Vec<i64> {
        self.earlier().quoted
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

/// Unread ones are compared as well, so that the reader knows which message's
/// text it shows with this one.
#[test]
fn an_unread_message_is_compared_too() {
    let conversation = Conversation::new();
    conversation.set(conversation.first, "is_read", "0");
    assert!(conversation.repeats());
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

/// A later message can be the one quoted, and can quote the same one.
#[test]
fn a_later_message_counts_by_what_stands_above_its_quote() {
    let missing = |later: &str| {
        let mut shown = Shown::new(quoting(QUESTION));
        shown.compare_other(&html(later), true);
        shown.can_be_missing()
    };
    assert!(!missing(QUESTION));
    assert!(missing(&format!(
        "<p>Fine</p>{ATTRIBUTION}<blockquote>{QUESTION}</blockquote>"
    )));
    assert!(missing(OTHER));
}

/// Only then can a quote be told to be of none of them.
#[test]
fn a_conversation_is_known_where_all_of_it_is_here() {
    let conversation = Conversation::new();
    let first = conversation.earlier().all;
    assert!(first.is_some() && first == conversation.earlier().all);
    // One that nobody could answer with this counts, too.
    conversation.set(conversation.first, "to_json", "[]");
    conversation.set(conversation.first, "from_addr", "mia@example.com");
    let earlier = conversation.earlier();
    assert!(earlier.quoted.is_empty());
    assert_eq!(earlier.others, [(conversation.first, false)]);
    assert_eq!(earlier.all, first);
    // Another one comes, and its body is still on the server at first.
    let more = conversation.add(1500, "mia@example.com", OTHER);
    let known = conversation.earlier().all;
    assert!(known.is_some() && known != first);
    conversation.set(more, "body_state", "none");
    assert_eq!(conversation.earlier().all, None);
    // One with a later date counts, as a clock can have been ahead.
    conversation.set(more, "date", "3000");
    assert_eq!(conversation.earlier().all, None);
    conversation.set(more, "body_state", "cached");
    let earlier = conversation.earlier();
    assert!(earlier.all.is_some() && earlier.all != first);
    assert_eq!(earlier.others, [(conversation.first, false), (more, true)]);
    let long = "x".repeat(MOST_BYTES + 1);
    conversation.add(1501, "mia@example.com", &long);
    assert_eq!(conversation.earlier().all, None);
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
