//! The page a message prints as: its subject, sender, recipients and date, and then the message
//! with the pictures that its reader shows.

use crate::email_document::{Pictures, PrintedPage, append_escaped, print_html};
use crate::mail::MailMessage;
use crate::renderer::HEADER_VALUE;
use crate::ui_message::{UiMessage, translated};
use crate::{AppWindow, MessageDetails};
use slint::Model;

/// The page for `message`. Nothing in it is fetched: `pictures` holds those from the web that are
/// here already.
pub(crate) fn of(app: &AppWindow, message: &MailMessage, pictures: Pictures) -> String {
    let html = match &message.html {
        Some(html) => html,
        None => &crate::mail::preview_document(&message.preview),
    };
    let line = |line: UiMessage| translated(app, &line).to_string();
    let head = head(
        &message.subject,
        &crate::mail_render_projection::message_details(message),
        [
            line(UiMessage::detail("From: {}", HEADER_VALUE)),
            line(UiMessage::detail("To: {}", HEADER_VALUE)),
            line(UiMessage::detail("Cc: {}", HEADER_VALUE)),
            line(UiMessage::detail("Date: {}", HEADER_VALUE)),
        ],
    );
    let page = PrintedPage {
        title: &message.subject,
        head: &head,
        pictures,
    };
    print_html(html, page)
}

/// The head has only its own text, whatever styles the message brings. Inline styles can't say
/// that, but the important rules of a page's first layer go before all later ones (CSS Cascading
/// 5, section 6.4).
const OWN_TEXT_ONLY: &str = "<style>@layer{#printed-head::before,#printed-head::after,\
     #printed-head *::before,#printed-head *::after{content:none !important}}</style>";

/// The lines above the message: who it is from, to and copied to, and when it was sent. `lines`
/// says them as a forwarded message's header does, with [`HEADER_VALUE`] where the value goes.
/// They follow the direction of the app's language, and each value its own.
fn head(subject: &str, details: &MessageDetails, lines: [String; 4]) -> String {
    let people = |people: &slint::ModelRc<slint::SharedString>| {
        people
            .iter()
            .map(|person| person.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let values = [
        details.from.to_string(),
        people(&details.to),
        people(&details.cc),
        details.date.to_string(),
    ];
    let rtl = unicode_bidi::get_base_direction(lines[0].as_str()) == unicode_bidi::Direction::Rtl;
    let (direction, side) = if rtl {
        ("rtl", "right")
    } else {
        ("ltr", "left")
    };

    let block = |rest: &str| style(&format!("display:block;direction:{direction};{rest}"));
    let value_style = style("display:inline;unicode-bidi:plaintext;font-size:10pt");
    let mut head = format!(
        "{OWN_TEXT_ONLY}<div id=\"printed-head\" style=\"{}\">",
        block(
            "margin:0 0 16pt;padding:0 0 8pt;border-bottom:1pt solid #999;background:#fff;\
             position:relative;z-index:2147483647"
        )
    );
    if !subject.trim().is_empty() {
        let style = block(&format!(
            "margin:0 0 6pt;font-size:15pt;font-weight:bold;unicode-bidi:plaintext;text-align:{side}"
        ));
        element(&mut head, "div", &style, subject);
    }
    let line_style = block("margin:0 0 2pt;font-size:10pt");
    for (line, value) in lines.iter().zip(&values) {
        if value.is_empty() {
            continue;
        }
        let (before, after) = line.split_once(HEADER_VALUE).unwrap_or((line, ""));
        head.push_str(&format!("<div style=\"{line_style}\">"));
        append_escaped(&mut head, before);
        element(&mut head, "span", &value_style, value);
        append_escaped(&mut head, after);
        head.push_str("</div>");
    }
    head.push_str("</div>");
    head
}

fn element(output: &mut String, name: &str, style: &str, text: &str) {
    output.push_str(&format!("<{name} style=\"{style}\">"));
    append_escaped(output, text);
    output.push_str(&format!("</{name}>"));
}

/// `declarations` as an inline style that looks the same whatever styles the message brings (CSS
/// Cascading 4, sections 3.2 and 6.1).
fn style(declarations: &str) -> String {
    let common =
        "all:initial;color:#000;font-family:sans-serif;line-height:1.4;overflow-wrap:anywhere";
    let declarations = common.split(';').chain(declarations.split(';'));
    declarations
        .map(|declaration| format!("{declaration} !important;"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::{ModelRc, VecModel};

    fn details() -> MessageDetails {
        let people = |people: &[&str]| {
            let people = people.iter().map(|&person| person.into());
            ModelRc::new(VecModel::from(people.collect::<Vec<_>>()))
        };
        MessageDetails {
            from: "Ada <b>Bold</b> <ada@example.com>".into(),
            to: people(&["Bo <bo@example.com>", "cy@example.com"]),
            cc: people(&[]),
            date: "Fri, Dec 25, 2026, 9:30 AM".into(),
            ..Default::default()
        }
    }

    fn line(name: &str) -> String {
        format!("{name}: {HEADER_VALUE}")
    }

    fn english() -> [String; 4] {
        ["From", "To", "Cc", "Date"].map(line)
    }

    /// What a person reads in `html`, a line for each block.
    fn lines(html: &str) -> Vec<String> {
        let text = crate::email_document::fallback(html);
        let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
        lines.map(str::to_owned).collect()
    }

    #[test]
    fn the_head_names_who_wrote_to_whom_and_when() {
        let head = head("Plans & \"more\"", &details(), english());
        assert_eq!(
            lines(&head),
            [
                "Plans & \"more\"",
                "From: Ada <b>Bold</b> <ada@example.com>",
                "To: Bo <bo@example.com>, cy@example.com",
                "Date: Fri, Dec 25, 2026, 9:30 AM",
            ]
        );
        assert!(!head.contains("<b>"));
        assert!(head.contains("direction:ltr !important") && !head.contains("direction:rtl"));
    }

    #[test]
    fn the_head_follows_the_direction_of_the_apps_language() {
        let arabic = ["من", "إلى", "نسخة", "التاريخ"];
        let with_subject = head("Plans", &details(), arabic.map(line));
        assert!(with_subject.contains("text-align:right !important"));
        let head = head("", &details(), arabic.map(line));
        assert!(head.contains("direction:rtl !important") && !head.contains("direction:ltr"));
        assert!(
            !head.contains("font-weight"),
            "no line for a missing subject"
        );
        assert!(lines(&head)[0].starts_with("من: Ada"));
    }

    #[test]
    fn the_head_keeps_its_look_beside_a_messages_styles() {
        let head = head("Plans", &details(), english());
        let page = print_html(
            "<style>div, span, p { display: none !important; color: white !important }
             div::before, span::before, u::before { content: 'More' !important }</style>
             <p>Hello</p><u>Later</u>",
            PrintedPage {
                title: "Plans",
                head: &head,
                pictures: Pictures::new(),
            },
        );
        let mut document = blitz_html::HtmlDocument::from_html(&page, Default::default());
        document.resolve(0.0);
        let shown = |selector: &str| {
            let node = document.query_selector(selector).unwrap().unwrap();
            let style = document.get_node(node).unwrap().primary_styles().unwrap();
            !style.clone_display().is_none()
        };
        assert!(!shown("p"));
        assert!(shown("body > div") && shown("body > div > div") && shown("span"));
        let has_more = |selector: &str| {
            let node = document.query_selector(selector).unwrap().unwrap();
            let element = document.get_node(node).unwrap().element_data().unwrap();
            element.before.is_some()
        };
        assert!(has_more("u"));
        assert!(!has_more("body > div") && !has_more("body > div > div") && !has_more("span"));
    }
}
