//! Exercise paste, draft recovery, replies and the MIME parts a recipient gets.
//! Set `FLECTAR_RTL_EML_DIR` to an empty directory to inspect the synthetic
//! messages in another mail client. No account or mail transport is involved.

use super::{
    HtmlPurpose, ParagraphDirection, PastedLayout, RichComposeDocument, with_plain_text_quotes,
};
use crate::compose_quote::ComposeQuote;
use flectar_mail_core::{
    mime::{OutgoingMessage, ParsedBody, build_message, header_fields, parse_message},
    models::Address,
};

#[test]
fn formatted_paste_through_draft_and_mime_preserves_logical_text() {
    let mut document = RichComposeDocument::default();
    document
        .paste_html(
            concat!(
                "<div dir='auto'>می\u{200c}روم</div>",
                "<div style='direction:ltr'>שלום 👩\u{200d}💻</div>",
                "<div dir='rtl' style='text-align:start'>Ada موعد</div>",
                r#"<div dir="rtl">موعد <span dir="ltr">12:30 UTC</span></div>"#,
            ),
            PastedLayout::Merge,
        )
        .unwrap();
    let text = "می\u{200c}روم\nשלום 👩\u{200d}💻\nAda موعد\nموعد 12:30 UTC";
    assert_eq!(document.text(), text);
    let draft = flectar_mail_core::mime::sanitize_html(&document.body_html().unwrap());
    let mut reopened = RichComposeDocument::default();
    reopened.load_html(&draft, text).unwrap();
    for (word, direction) in [
        ("می", ParagraphDirection::Auto),
        ("שלום", ParagraphDirection::Ltr),
        ("Ada", ParagraphDirection::Rtl),
        ("12:30", ParagraphDirection::Rtl),
    ] {
        assert_eq!(
            reopened.paragraph_style(text.find(word).unwrap()).direction,
            direction
        );
    }

    let rich = reopened
        .body_html_with(HtmlPurpose::Outgoing, false, None, |_| None)
        .unwrap();
    let plain = reopened.plain_text();
    let received = message("Paragraph direction", &plain, Some(&rich));
    assert_eq!(
        received
            .text
            .unwrap()
            .replace("\r\n", "\n")
            .trim_end_matches('\n'),
        text
    );
    let html = received.html.unwrap();
    assert!(html.contains("<div dir=\"rtl\">می\u{200c}روم</div>"));
    assert!(html.contains("<div dir=\"ltr\">שלום 👩\u{200d}💻</div>"));
    assert!(
        html.contains(r#"<div dir="rtl" align="right" style="text-align:right">Ada موعد</div>"#)
    );
    let appointment = r#"<div dir="rtl">موعد <span dir="ltr">12:30 UTC</span></div>"#;
    assert!(html.contains(appointment));
    let quote = ComposeQuote::reply("Ada wrote:", text, Some(&html));
    let (_, reply) = quote.below("Thanks!", None);
    assert!(reply.contains(appointment));
}

#[test]
fn mixed_reply_keeps_list_markers_quote_levels_and_punctuation_in_both_parts() {
    let text = concat!(
        "١٢ — السَّلَامُ عليكم\n",
        "Hello, Ada!\n\n",
        "مرحباً (Ada) 42\n",
        "1. موعد 12:30 UTC\n",
        "2. Review (42)\n",
        "• رابط https://team.example/a?b=1\n",
        "• Email ada@team.example\n",
        "Ada موعد",
    );
    let mut document = RichComposeDocument::default();
    let time = text.find("12:30 UTC").unwrap();
    document.load(text, time as i32, (time + "12:30 UTC".len()) as i32);
    document
        .paste_html(r#"<span dir="ltr">12:30 UTC</span>"#, PastedLayout::Merge)
        .unwrap();
    assert_eq!(document.text(), text);
    let end = text.len() as i32;
    document.format("direction:rtl", text, end, end);
    let rich = document.body_html_with(HtmlPurpose::Outgoing, true, None, |_| None);
    let quote = ComposeQuote::reply("Ada wrote:", "الاجتماع غداً.\n> Earlier (12:30 UTC).", None);
    let (plain, html) = quote.below(&document.plain_text(), rich);
    for dir in ["rtl", "ltr"] {
        assert!(html.contains(&format!(r#"<blockquote type="cite" dir="{dir}""#)));
    }
    let plain = with_plain_text_quotes(&plain);
    let expected = format!("{text}\n\nAda wrote:\n> الاجتماع غداً.\n>> Earlier (12:30 UTC).");
    for (subject, body) in [("Mixed reply", Some(html.as_str())), ("Plain reply", None)] {
        let received = message(subject, &plain, body);
        assert_eq!(
            received
                .text
                .unwrap()
                .replace("\r\n", "\n")
                .trim_end_matches('\n'),
            expected,
        );
        if body.is_none() {
            continue;
        }
        // The receiving sanitizer adds rel to links and drops type on quotes.
        // Check the destination, visible text and quote edges after that pass.
        let html = received.html.unwrap();
        for fragment in [
            r#"<div dir="rtl">١٢ — السَّلَامُ عليكم</div>"#,
            "<div>Hello, Ada!</div><div><br></div>",
            r#"<div dir="rtl">مرحباً (Ada) 42</div>"#,
            r#"<ol dir="rtl"><li dir="rtl">موعد <span dir="ltr">12:30 UTC</span></li>"#,
            r#"<li dir="ltr" style="text-align:left;margin-left:2.5em">Review (42)</li></ol>"#,
            r#"<ul dir="rtl"><li dir="rtl">رابط <a href="https://team.example/a?b=1""#,
            ">https://team.example/a?b=1</a></li>",
            r#"<li dir="ltr" style="text-align:left;margin-left:2.5em">Email ada@team.example</li></ul>"#,
            r#"<div dir="rtl">Ada موعد</div>"#,
            r#"<blockquote dir="rtl" style="margin:0 .8ex 0 0;border-right:"#,
            r#"<blockquote dir="ltr" style="margin:0 0 0 .8ex;border-left:"#,
            "<div dir=\"ltr\">Earlier (12:30 UTC).</div></blockquote></blockquote>",
        ] {
            assert!(html.contains(fragment), "missing {fragment:?} in {html}");
        }
    }
}

fn message(subject: &str, plain: &str, html: Option<&str>) -> ParsedBody {
    let address = |email: &str| Address {
        name: None,
        email: email.to_owned(),
    };
    let (_, raw) = build_message(&OutgoingMessage {
        from: address("sender@example.test"),
        reply_to: None,
        to: &[address("recipient@example.test")],
        cc: &[],
        bcc: &[],
        subject,
        body_text: plain,
        body_html: html,
        in_reply_to: None,
        references: &[],
        message_id: None,
        message_id_domain: "example.test",
        attachments: vec![],
        receipt_to: &[],
        importance: Default::default(),
    })
    .unwrap();
    // The reader can synthesize HTML from plain text. Check the original
    // MIME type here, before parsing the message for display.
    let fields = header_fields(&raw);
    let content_type = fields
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("Content-Type"))
        .expect("outgoing content type")
        .1
        .split(';')
        .next()
        .unwrap()
        .trim();
    let expected = if html.is_some() {
        "multipart/alternative"
    } else {
        "text/plain"
    };
    assert_eq!(content_type, expected);
    if let Some(dir) = std::env::var_os("FLECTAR_RTL_EML_DIR") {
        use std::{fs::File, io::Write, path::Path};
        let name = format!("{}.eml", subject.to_ascii_lowercase().replace(' ', "-"));
        File::create_new(Path::new(&dir).join(name))
            .expect("set FLECTAR_RTL_EML_DIR to an empty directory")
            .write_all(&raw)
            .unwrap();
    }
    parse_message(&raw).unwrap()
}
