use super::*;
use crate::config::Paths;
use crate::db::testutil;

/// An attachment's name, type and Content-ID.
type Part = (&'static str, &'static str, Option<&'static str>);

/// What a template starts with that is made from a message with this subject,
/// these bodies and these attachments.
async fn template(
    subject: &'static str,
    text: Option<&'static str>,
    html: Option<&'static str>,
    parts: &'static [Part],
) -> Option<TemplateFromMessage> {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let id = core
        .db
        .write(move |conn| {
            testutil::seed_account(conn);
            let (_, id) = testutil::seed_message(conn, "pat@example.com", subject, false);
            repo::messages::store_body(conn, id, text, html, None, !parts.is_empty(), None)?;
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
        let made = template("The door", None, html, parts).await.unwrap();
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
    own_lines(text, "Prices").join("\n")
}

fn own_html(html: &str) -> String {
    own(&source(None, Some(html), parse(html).as_ref(), true).0)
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
        "Hi,\n\nwe have:\n\n• Doors\n• Windows <https://example.com/w>\na  b\nBye"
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
    let read = |text| source(Some(text), Some(html), parse(html).as_ref(), true).0;
    assert!(read("Open this in a browser.").starts_with("The door is 100"));
    let text = "The door is 100 and the\nwindow is 80, both with fitting.";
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
    ] {
        let part = source(None, Some(html), parse(html).as_ref(), true).1;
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
    let without = |text| without_signature(own_lines(text, "Prices"), &signatures).join("\n");
    assert_eq!(without("It is 100.\n\nPat Smith\nDoors\n"), "It is 100.");
    for text in ["Pat Smith\nDoors", "It is 100.\nPat Smith\nDoors", "Doors"] {
        assert_eq!(without(text), text);
    }
}
