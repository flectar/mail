use super::*;
use crate::config::Paths;
use crate::db::testutil;

/// An attachment's name, type and Content-ID.
type Part = (&'static str, &'static str, Option<&'static str>);

/// What a template starts with that is made from a message with this subject,
/// these bodies and these attachments. One without a text part is read as it
/// comes from a server, and stored with the text that gives it.
async fn template(
    subject: &'static str,
    text: Option<&str>,
    html: Option<&str>,
    parts: &'static [Part],
) -> Option<TemplateFromMessage> {
    template_answering(&[], subject, text, html, parts).await
}

/// The same for a message that refers to others.
async fn template_answering(
    references: &'static [&'static str],
    subject: &'static str,
    text: Option<&str>,
    html: Option<&str>,
    parts: &'static [Part],
) -> Option<TemplateFromMessage> {
    let (text, html) = match (text, html) {
        (None, Some(html)) => {
            let raw = format!("Content-Type: text/html; charset=utf-8\r\n\r\n{html}");
            let read = crate::mime::parse_message(raw.as_bytes()).unwrap();
            assert!(read.text.is_some());
            (read.text, read.html)
        }
        (text, html) => (text.map(str::to_owned), html.map(str::to_owned)),
    };
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let id = core
        .db
        .write(move |conn| {
            testutil::seed_account(conn);
            let (_, id) = testutil::seed_message(conn, "pat@example.com", subject, false);
            let references: Vec<String> = references.iter().map(|&id| id.into()).collect();
            repo::messages::insert_references(conn, id, &references)?;
            repo::messages::store_body(
                conn,
                id,
                text.as_deref(),
                html.as_deref(),
                None,
                !parts.is_empty(),
                None,
            )?;
            for (name, mime_type, content_id) in parts {
                conn.execute(
                    "INSERT INTO attachments
                     (message_id, filename, mime_type, content_id, size, is_inline)
                     VALUES (?1, ?2, ?3, ?4, 3, ?4 IS NOT NULL)",
                    rusqlite::params![id, name, mime_type, content_id],
                )?;
            }
            Ok(id)
        })
        .await
        .unwrap();
    let made = core.template_from_message(id).await.unwrap();
    assert!(core.list_snippets().await.unwrap().is_empty());
    made
}

#[tokio::test]
async fn a_template_from_a_message_takes_its_subject_and_what_the_sender_wrote() {
    let made = template(
        "Re: Our prices",
        Some("Hi Sam,\n\nthe door is 100.\n\n-- \nPat\n\nOn Monday, Sam wrote:\n> How much?"),
        None,
        &[],
    )
    .await;
    assert_eq!(
        made,
        Some(TemplateFromMessage {
            subject: "Our prices".into(),
            body: "Hi Sam,\n\nthe door is 100.".into(),
            leaves_out: false,
        })
    );
}

#[tokio::test]
async fn a_template_from_a_message_tells_when_it_leaves_something_out() {
    const DOOR: Part = ("door.png", "image/png", Some("door"));
    const PRICES: Part = ("prices.pdf", "application/pdf", None);
    let left_out = async |html: Option<&'static str>, parts: &'static [Part]| {
        let made = template("Re: The door", None, html, parts).await.unwrap();
        made.leaves_out
    };
    let shown = Some("<p>The door:</p><img src=\"cid:door\">");
    let quoted = Some("<p>Thanks</p><blockquote><img src=\"cid:door\"></blockquote>");
    assert!(left_out(shown, &[DOOR]).await);
    assert!(!left_out(quoted, &[DOOR]).await);
    assert!(left_out(None, &[PRICES]).await);
    assert!(!left_out(Some("<p>The door</p>"), &[]).await);
}

#[tokio::test]
async fn an_encrypted_message_makes_no_template() {
    let armored = "-----BEGIN PGP MESSAGE-----\n\nhQEM\n-----END PGP MESSAGE-----";
    assert_eq!(template("Plans", Some(armored), None, &[]).await, None);
    const ENVELOPED: Part = ("smime.p7m", "application/pkcs7-mime", None);
    assert_eq!(template("Plans", None, None, &[ENVELOPED]).await, None);
}

#[tokio::test]
async fn a_forwarded_message_stays_in_the_template() {
    let forwarded = "Please use this one.\n\n---------- Forwarded message ----------\n\
        From: Ana\nDate: Monday\nSubject: Prices\n\nThe door is 100.";
    for subject in ["Fwd: Prices", "WG: Prices"] {
        let made = template(subject, Some(forwarded), None, &[]).await.unwrap();
        assert_eq!((&*made.subject, &*made.body), ("Prices", forwarded));
    }
    let html = "<div>Please use this one.</div><div class=\"gmail_quote\">\
        <div>From: Ana</div><blockquote>The door is 100.</blockquote></div>";
    let made = template("Fwd: Prices", None, Some(html), &[])
        .await
        .unwrap();
    assert_eq!(
        made.body,
        "Please use this one.\nFrom: Ana\nThe door is 100."
    );
}

/// With nothing of the sender's own the template would start empty.
#[tokio::test]
async fn a_message_that_only_quotes_gives_the_quote() {
    let made = template("Re: Prices", Some("> The door is 100."), None, &[]).await;
    assert_eq!(made.unwrap().body, "> The door is 100.");
}

/// What `text` says besides its quotes and its signature, in a message about
/// prices.
fn own(text: &str) -> String {
    own_lines(text, "Prices", Parts::Answer).join("\n")
}

/// The text of HTML that came without a text part, in an answer.
fn own_html(html: &str) -> String {
    own(&read_html(html, Parts::Answer).0)
}

fn read_html(html: &str, parts: Parts) -> (String, Option<Element>) {
    let text = html_to_text(html);
    source(Some(&text), Some(html), parse(html).as_ref(), parts)
}

#[test]
fn an_answer_below_or_between_a_quote_stays() {
    assert_eq!(
        own(
            "On Tue, 3 Nov 2026 at 10:00, Ana <ana@example.com>\nwrote:\n> How much?\n\nIt is 100."
        ),
        "It is 100."
    );
    assert_eq!(
        own("Hi Ana,\n\nAna wrote:\n\n> How much?\n100.\n> And when?\nOn Friday.\n\n-- \nPat"),
        "Hi Ana,\n\n100.\nOn Friday."
    );
    // The line above the quote's own is the sender's.
    assert_eq!(own("It is 100.\nana wrote:\n> How much?"), "It is 100.");
}

#[test]
fn a_quote_without_marks_ends_the_text_at_its_header() {
    assert_eq!(
        own("It is 100.\n\nAm 03.11.2026 um 10:00 schrieb Ana:\n\nHow much?"),
        "It is 100."
    );
    let header = "From: Ana\nSent: Monday\nTo: Pat\nSubject: RE: Prices\n\nHow much?";
    for rule in [
        "",
        "-----Original Message-----\n",
        "________________________________\n",
    ] {
        assert_eq!(own(&format!("It is 100.\n\n{rule}{header}")), "It is 100.");
    }
}

#[test]
fn text_that_only_looks_like_a_quote_stays() {
    for text in [
        "Please fill this in:\n\nName:\nAddress:\nPhone:\n\nThank you",
        "Offer\n__________________\nDoor: 100\nWindow: 80\nTotal: 180",
        "As my father always wrote:\n\nMeasure twice.",
        "One\n----- Two -----\nThree",
    ] {
        assert_eq!(own(text), text);
    }
    let parted = format!("Prices\n--\n{}", "A door\n".repeat(11));
    assert_eq!(own(&parted), parted.trim_end());
    assert_eq!(own("It is 100.\n--\nPat\nDoors"), "It is 100.");
    assert_eq!(own("It is 100.\n\nSent from my phone"), "It is 100.");
}

#[test]
fn html_gives_its_lists_and_links_without_the_quote() {
    assert_eq!(
        own_html(
            "<p>Hi,</p><p>we have:</p><ul><li>Doors</li><li><a href=\"https://example.com/w\">Windows</a></li></ul>\
             <div style=\"display:none\">Not shown</div><pre>a  b</pre>\
             <div class=\"moz-cite-prefix\">On Monday Ana wrote:</div><blockquote type=\"cite\">How much?</blockquote>\
             <p>Bye</p>"
        ),
        "Hi,\n\nwe have:\n\n• Doors\n• Windows <https://example.com/w>\n\na  b\nBye"
    );
    let indented = "<div>Doors</div><blockquote style=\"margin:0 0 0 40px;border:none;padding:0px\">100</blockquote>";
    assert_eq!(own_html(indented), "Doors\n100");
    let bar = "<div>Doors</div><blockquote style=\"border:none;border-left:solid blue 1.5pt\">100</blockquote>";
    assert_eq!(own_html(bar), "Doors");
    assert_eq!(
        own_html(
            "<div>It is 100.</div><div id=\"divRplyFwdMsg\">From: Ana</div><div>How much?</div>"
        ),
        "It is 100."
    );
}

#[test]
fn a_text_part_that_stands_in_for_the_message_gives_way_to_its_html() {
    let html = "<p>The door is 100 and the window is 80, both with fitting.</p>";
    let read = |text| source(Some(text), Some(html), parse(html).as_ref(), Parts::Answer).0;
    assert!(read("Open this in a browser.").starts_with("The door is 100"));
    let text = "The door is 100 and the\r\nwindow is 80, both with fitting.";
    assert_eq!(read(text), text);
}

#[test]
fn only_what_somebody_sees_counts_as_left_out() {
    for (html, more) in [
        ("<img src=\"cid:a\">", true),
        ("<img src=\"cid:a\" width=\"600\" height=\"200\">", true),
        ("<img src=\"cid:a\" width=\"100%\">", true),
        ("<img src=\"cid:a\" width=\"1\" height=\"1\">", false),
        (
            "<img src=\"cid:a\" style=\"width: 1px; height: 1px\">",
            false,
        ),
        ("<img src=\"cid:a\" style=\"display:none\">", false),
        ("<p>It is <b>100</b></p>", true),
        (
            "<p>It is <span style=\"font-weight: 700\">100</span></p>",
            true,
        ),
        ("<ul><li>100</li></ul>", true),
        ("<a href=\"https://example.com/\">Prices</a>", true),
        (
            "<a href=\"https://example.com/\">https://example.com</a>",
            false,
        ),
        (
            "<a href=\"mailto:ana@example.com\">ana@example.com</a>",
            false,
        ),
        ("<div dir=\"ltr\">It is 100<br></div>", false),
        ("<div>It is <font color=\"red\">100</font></div>", true),
        (
            "<div>It is <span style=\"color:#c00\">100</span></div>",
            true,
        ),
        (
            "<div>It is <span style=\"font-size:20pt\">100</span></div>",
            true,
        ),
        (
            "<div style=\"color:rgb(0, 0, 0);font-size:12pt\">It is</div>\
             <div style=\"color:#222;font-size:12pt\">100</div>",
            false,
        ),
    ] {
        let part = read_html(html, Parts::Answer).1;
        assert_eq!(
            part.as_ref().is_some_and(has_more_than_text),
            more,
            "{html}"
        );
    }
}

#[test]
fn the_accounts_own_signature_goes_without_a_separator_too() {
    let signatures = [Signature {
        id: "1".into(),
        account_id: 1,
        name: "Work".into(),
        html: "<div>Pat Smith</div><div>Doors</div>".into(),
    }];
    let without = |text| {
        without_signature(own_lines(text, "Prices", Parts::Unsigned), &signatures).join("\n")
    };
    assert_eq!(without("It is 100.\n\nPat Smith\nDoors\n"), "It is 100.");
    for text in ["Pat Smith\nDoors", "It is 100.\nPat Smith\nDoors", "Doors"] {
        assert_eq!(without(text), text);
    }
}

/// HTML alone, as a server sends it: what its text leaves out is there.
#[tokio::test]
async fn mail_that_is_html_alone_keeps_its_lists_and_links() {
    let html = "<p>Hi Sam,</p><p>our <b>prices</b>:</p><ul><li>Door: 100</li>\
        <li>Window: 80</li></ul><p><a href=\"https://example.com/fitting\">Fitting</a> \
        is included.</p><blockquote>How much?</blockquote>";
    let made = template("Re: Prices", None, Some(html), &[]).await.unwrap();
    assert_eq!(
        made.body,
        "Hi Sam,\n\nour prices:\n\n• Door: 100\n• Window: 80\n\n\
         Fitting <https://example.com/fitting> is included."
    );
    assert!(made.leaves_out);
}

#[test]
fn a_sentence_with_a_word_for_writing_ends_nothing() {
    for text in [
        "Bonjour,\n\nmerci de confirmer par écrit à contact@example.com :\n\nNom\nAdresse",
        "Bonjour,\n\ncomme décrit le 03/11/2026 à 10:00 :\n\nNom\nAdresse",
        "Hallo,\n\nbitte an info@example.com senden, wie beschrieben:\n\nName\nAdresse",
        "Hallo,\n\nmit dem am 03.11.2026 um 10:00 unterschriebenen Vertrag:\n\nName",
        "Send det til info@example.com som beskrevet:\n\nNavn\nAdresse",
        "At 10:00 the customer wrote:\n\nThe door is stuck.",
        "Hi,\n\nas we wrote on 03.11.2026 at 10:00:\n\nThe door is 100.",
        "الاجتماع يوم 3/11/2026 الساعة 10:00 في مكتب المدير:\n\nالاسم",
        "הפגישה ב-3.11.2026 בשעה 10:00, לפי המכתב:\n\nשם",
        "2026년 11월 3일 10:00까지 아래 양식을 작성해 주세요:\n\n이름",
        "2026年11月3日 10:00のメッセージの件：\n\n名前",
    ] {
        assert_eq!(own(text), text);
    }
    for header in [
        "Le mar. 3 nov. 2026 à 10:00, Ana a écrit :",
        "3 нояб. 2026 г. в 10:00 Ана написала:",
        "Ana 于2026年11月3日周二 10:00写道：",
        "2026/11/03 10:00、Ana のメッセージ:",
        "2026년 11월 3일 (화) 오전 10:00, Ana님이 작성:",
        "בתאריך 3.11.2026 בשעה 10:00, Ana כתב:",
        "في 3/11/2026 10:00، كتب Ana:",
    ] {
        assert_eq!(own(&format!("100.\n\n{header}\n\n?")), "100.", "{header}");
    }
}

#[test]
fn a_header_over_two_lines_goes_and_a_sentence_above_it_stays() {
    assert_eq!(
        own(
            "100.\n\nAm Di., 3. Nov. 2026 um 10:00 Uhr schrieb Ana Beispiel <\n\
             ana@example.com>:\n\n> Was kostet das?"
        ),
        "100."
    );
    for header in [
        "On Tue, 3 Nov 2026 at 10:00, Ana Maria\nBeispiel <ana@example.com> wrote:",
        "Am Di., 3. Nov. 2026 um 10:00 schrieb Ana Maria\nBeispiel <ana@example.com>:",
    ] {
        assert_eq!(own(&format!("100.\n\n{header}\n\n> ?")), "100.");
    }
    assert_eq!(
        own("See you on 3/11 at 10:00.\nana wrote:\n> When?"),
        "See you on 3/11 at 10:00."
    );
    let text = "Sent from my workshop, the door takes a week.\n\nPat";
    assert_eq!(own(text), text);
}

#[test]
fn details_the_sender_listed_are_no_header() {
    let party = "Hi,\n\nEvent: Summer party\nDate: Friday\nPlace: Room 2\n\nBring a friend.";
    let form = "Please send:\n\nName:\nSubject: Summer party\nPhone:\n\nThank you";
    let prices = "Door: 100\nWindow: 80\nFrom: Ana\nTo: Pat\nSubject: Summer party\n\nHi";
    let times = "Hi,\n\nFrom: 10:00\nTo: 12:00\nEvent: Summer party\n\nBring a friend.";
    let days = "Hi,\n\nFrom: 3/11\nTo: 5/11\nEvent: Summer party\n\nBring a friend.";
    for text in [party, form, prices, times, days] {
        for parts in [Parts::Answer, Parts::Unsigned] {
            assert_eq!(own_lines(text, "Summer party", parts).join("\n"), text);
        }
    }
    let header = "Hi,\n\nFrom: Ana <ana2026@example.com>\nTo: Pat\nSubject: Summer party\n\nWhen?";
    let made = |parts| own_lines(header, "Summer party", parts).join("\n");
    assert_eq!(made(Parts::Answer), "Hi,");
    assert_eq!(made(Parts::Unsigned), header);
}

#[test]
fn an_answer_in_the_box_around_a_quote_stays() {
    for class in ["gmail_quote", "gmail_quote gmail_quote_container"] {
        let html = format!(
            "<div>Hi Ana,</div><div class=\"{class}\"><div class=\"gmail_attr\">On Monday Ana:</div>\
             <blockquote class=\"gmail_quote\">How much?</blockquote><div>100.</div>\
             <blockquote class=\"gmail_quote\">And when?</blockquote><div>On Friday.</div></div>"
        );
        assert_eq!(own_html(&html), "Hi Ana,\n100.\nOn Friday.");
    }
}

/// A message that answers none quotes on purpose.
#[tokio::test]
async fn a_quotation_in_a_new_message_stays() {
    let html = "<div>My father said</div><blockquote type=\"cite\">Measure twice.</blockquote>\
        <div class=\"gmail_signature\">Pat</div>";
    let made = async |subject: &'static str, text: Option<&str>, html: Option<&str>| {
        template(subject, text, html, &[]).await.unwrap().body
    };
    assert_eq!(
        made("Doors", None, Some(html)).await,
        "My father said\nMeasure twice."
    );
    assert_eq!(
        made("[Shop] Doors", None, Some(html)).await,
        "My father said\nMeasure twice."
    );
    assert_eq!(
        made("[Shop] Re: Doors", None, Some(html)).await,
        "My father said"
    );
    let text = "My father wrote:\n> Measure twice.";
    assert_eq!(made("Doors", Some(text), None).await, text);
}

/// Some apps change an answer's subject, and some write what a forward refers
/// to as well.
#[tokio::test]
async fn what_a_message_refers_to_makes_it_an_answer_but_no_forward() {
    let text = "It is 100.\n\nAna wrote:\n> How much?";
    let made = async |references: &'static [&'static str], subject: &'static str| {
        let made = template_answering(references, subject, Some(text), None, &[]).await;
        made.unwrap().body
    };
    assert_eq!(made(&["ana-1@example.com"], "Doors").await, "It is 100.");
    assert_eq!(made(&[], "Doors").await, text);
    for subject in ["Fwd: Doors", "[Shop] WG: Doors"] {
        assert_eq!(made(&["ana-1@example.com"], subject).await, text);
    }
}

#[tokio::test]
async fn html_too_deep_to_read_counts_as_formatted() {
    let html = format!("{}100{}", "<div>".repeat(400), "</div>".repeat(400));
    assert!(parse(&html).is_none());
    let made = template("Prices", Some("100"), Some(&html), &[]).await;
    let made = made.unwrap();
    assert_eq!((&*made.body, made.leaves_out), ("100", true));
}
