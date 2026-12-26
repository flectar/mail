//! The page a message prints as: its subject, sender, recipients and date, what the line above it
//! says of the sender, and then the message with the pictures that its reader shows.

use crate::email_document::{Pictures, PrintedPage, append_escaped, print_html};
use crate::mail::MailMessage;
use crate::renderer::HEADER_VALUE;
use crate::ui_message::{UiMessage, translated};
use crate::{AppWindow, I18n, MessageDetails, ui_language};
use slint::{ComponentHandle, Model};

/// The page for `message`. Nothing in it is fetched: `pictures` holds those from the web that are
/// here already.
pub(crate) fn of(app: &AppWindow, message: &MailMessage, pictures: Pictures) -> String {
    let html = match &message.html {
        Some(html) => html,
        None => &crate::mail::preview_document(&message.preview),
    };
    let line = |line: UiMessage| translated(app, &line).to_string();
    // As the reader names a message without one.
    let subject = match message.subject.as_str() {
        "" => app.global::<I18n>().invoke_notification_no_subject().into(),
        subject => subject.to_owned(),
    };
    let language = ui_language::normalized_language_preference(&app.get_language_mode());
    let head = head(
        &ui_language::selected_language(language).replace('_', "-"),
        &subject,
        &crate::mail_render_projection::message_details(message, false, &[]),
        crate::sender_warning::sentence(app, message).as_deref(),
        [
            line(UiMessage::detail("From: {}", HEADER_VALUE)),
            line(UiMessage::detail("To: {}", HEADER_VALUE)),
            line(UiMessage::detail("Cc: {}", HEADER_VALUE)),
            line(UiMessage::detail("Date: {}", HEADER_VALUE)),
        ],
    );
    let page = PrintedPage {
        title: &subject,
        head: &head,
        pictures,
    };
    print_html(html, page)
}

/// The lines above the message: who it is from, to and copied to, and when it was sent. `lines`
/// says them as a forwarded message's header does, with [`HEADER_VALUE`] where the value goes.
/// They follow the direction of the app's `language`, and the subject, each person and the date
/// their own. `doubt` is what the account's server says against the sender, under their line.
fn head(
    language: &str,
    subject: &str,
    details: &MessageDetails,
    doubt: Option<&str>,
    lines: [String; 4],
) -> String {
    let values = [
        vec![details.from.text.clone()],
        details.to.iter().map(|person| person.text).collect(),
        details.cc.iter().map(|person| person.text).collect(),
        vec![details.date.clone()],
    ];
    let rtl = unicode_bidi::get_base_direction(lines[0].as_str()) == unicode_bidi::Direction::Rtl;
    let (direction, side) = if rtl {
        ("rtl", "right")
    } else {
        ("ltr", "left")
    };

    let mut head = format!(
        "<div id=\"printed-head\" lang=\"{language}\" style=\"direction:{direction};\
         margin:0 0 16pt;padding:0 0 8pt;border-bottom:1pt solid #999;position:relative;z-index:1;\
         background:#fff;color:#000;font:10pt/1.4 sans-serif;overflow-wrap:anywhere\">"
    );
    let subject_style = format!(
        "margin:0 0 6pt;font-size:15pt;font-weight:bold;unicode-bidi:plaintext;text-align:{side}"
    );
    element(&mut head, "div", &subject_style, subject);
    for (row, (line, values)) in lines.iter().zip(&values).enumerate() {
        if row == 1
            && let Some(doubt) = doubt
        {
            element(&mut head, "div", "margin:0 0 2pt", doubt);
        }
        if values.iter().all(|value| value.is_empty()) {
            continue;
        }
        let (before, after) = line.split_once(HEADER_VALUE).unwrap_or((line, ""));
        head.push_str("<div style=\"margin:0 0 2pt\">");
        append_escaped(&mut head, before);
        for (index, value) in values.iter().enumerate() {
            if index > 0 {
                head.push_str(", ");
            }
            element(&mut head, "span", "unicode-bidi:plaintext", value);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MessagePerson;
    use slint::{ModelRc, VecModel};

    fn person(text: &str) -> MessagePerson {
        MessagePerson {
            text: text.into(),
            ..Default::default()
        }
    }

    fn details() -> MessageDetails {
        let people = |people: &[&str]| {
            let people = people.iter().map(|text| person(text));
            ModelRc::new(VecModel::from(people.collect::<Vec<_>>()))
        };
        MessageDetails {
            from: person("Ada <b>Bold</b> <ada@example.com>"),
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
        let head = head("en", "Plans & \"more\"", &details(), None, english());
        assert_eq!(
            lines(&head),
            [
                "Plans & \"more\"",
                "From: Ada <b>Bold</b> <ada@example.com>",
                "To: Bo <bo@example.com>, cy@example.com",
                "Date: Fri, Dec 25, 2026, 9:30 AM",
            ]
        );
        assert!(head.contains("<div id=\"printed-head\" lang=\"en\" "));
        assert!(!head.contains("<b>"));
        assert!(head.contains("direction:ltr") && !head.contains("direction:rtl"));
    }

    #[test]
    fn what_the_server_says_of_the_sender_stands_under_them() {
        let doubt = "It's unclear whether <ada@example.com> sent this message.";
        let head = head("en", "Plans", &details(), Some(doubt), english());
        assert_eq!(
            lines(&head)[1..4],
            [
                "From: Ada <b>Bold</b> <ada@example.com>",
                doubt,
                "To: Bo <bo@example.com>, cy@example.com",
            ]
        );
    }

    #[test]
    fn the_head_follows_the_direction_of_the_apps_language() {
        let arabic = ["من", "إلى", "نسخة", "التاريخ"];
        let head = head("ar", "Plans", &details(), None, arabic.map(line));
        assert!(head.contains("text-align:right"));
        assert!(head.contains("direction:rtl") && !head.contains("direction:ltr"));
        assert!(lines(&head)[1].starts_with("من: Ada"));
    }

    #[test]
    fn each_recipient_follows_the_direction_of_their_own_name() {
        let people = ["علي حسن <ali@example.com>", "Bob Stone <bob@example.com>"];
        let details = MessageDetails {
            to: ModelRc::new(VecModel::from(people.map(person).to_vec())),
            ..details()
        };
        let head = head("en", "Plans", &details, None, english());
        let document = blitz_html::HtmlDocument::from_html(&head, Default::default());
        let spans = document.query_selector_all("#printed-head span").unwrap();
        let text = |&node| document.get_node(node).unwrap().text_content();
        let spans: Vec<String> = spans.iter().map(text).collect();
        assert_eq!(spans[1..3], people);
        assert_eq!(head.matches("</span>, <span ").count(), 1);
    }
}
