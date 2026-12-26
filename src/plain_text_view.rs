//! Plain text as the reader shows it (#544): quote levels as bars beside
//! the quoted text, links that open, the signature set back, and a
//! fixed-width font if chosen. Also how messages show when they open, and
//! the ones the user switched from that.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use flectar_mail_core::mime::flowed::quote_marks;
use flectar_mail_core::models::MessageView;
use parley::BaseDirection;
use slint::ComponentHandle;
use unicode_bidi::{Direction, get_base_direction};

use crate::email_document::{LineDirections, append_escaped, close_quotes, quote_directions};
use crate::mail::MailMessage;
use crate::reader_host::ReaderRef;
use crate::{AppWindow, InboxState};

/// The Usenet signature separator. The lines after it are the signature.
const SIGNATURE_SEPARATOR: &str = "-- ";
/// The bar color of each quote level, from the first. Deeper levels take
/// the last.
const LEVEL_COLORS: [&str; 5] = ["#729fcf", "#ad7fa8", "#8ae234", "#fcaf3e", "#e9b96e"];
/// Text in the font the message reads in, or in the fixed-width one, at the
/// same size: a plain `monospace` would make it smaller, as in browsers. Each
/// line is a block of its own, so that an empty one keeps its height in any
/// engine, where a newline at the edge of a `pre` would not.
const STYLE: &str = "body{margin:0;padding:32px;line-height:1.6;color:#303348;\
font-family:Arial,sans-serif;white-space:pre-wrap;overflow-wrap:anywhere}\
body.fixed{font-family:monospace,monospace}\
blockquote{margin:.4em 0;padding-inline-start:1ex;border-inline-start:2px solid}";
/// Sets the signature back.
const SIGNATURE_STYLE: &str = ".signature{opacity:.6}";

/// How plain text looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) fixed_width: bool,
    pub(crate) direction: BaseDirection,
}

/// `text` as an HTML document for the reader. Each line is a `div` that wraps
/// with the window, and an empty one holds a `br`. A run of quoted lines goes
/// in a `blockquote` for each level, without its quote marks. Web and email
/// addresses link.
pub(crate) fn document(text: &str, look: Look) -> String {
    let mut html = String::with_capacity(text.len() + text.len() / 4 + 1024);
    html.push_str("<html><head><style>");
    html.push_str(STYLE);
    html.push_str(SIGNATURE_STYLE);
    // Let the layout engine resolve each decoded line independently, but for
    // those that go on with a paragraph in another direction. This leaves the
    // container's direction (and thus the quote bar) unchanged.
    let automatic = look.direction == BaseDirection::Auto;
    if automatic {
        html.push_str("div:not(.signature):not([dir]){unicode-bidi:plaintext}");
    }
    let mut nested = String::from("blockquote");
    for color in LEVEL_COLORS {
        html.push_str(&nested);
        html.push_str("{border-color:");
        html.push_str(color);
        html.push('}');
        nested.push_str(" blockquote");
    }
    html.push_str("</style></head><body class=\"plain");
    if look.fixed_width {
        html.push_str(" fixed");
    }
    html.push('"');
    match look.direction {
        BaseDirection::Auto => {}
        BaseDirection::Ltr => html.push_str(" dir=\"ltr\""),
        BaseDirection::Rtl => html.push_str(" dir=\"rtl\""),
    }
    html.push('>');
    let mut quotes = automatic
        .then(|| {
            quote_directions(
                text.lines()
                    .take_while(|line| *line != SIGNATURE_SEPARATOR)
                    .map(quote_marks),
            )
        })
        .into_iter()
        .flatten();
    let mut directions = LineDirections::default();
    let mut depth = 0;
    let mut in_signature = false;
    for line in text.lines() {
        if !in_signature && line == SIGNATURE_SEPARATOR {
            close_quotes(&mut html, &mut depth, 0);
            html.push_str("<div class=\"signature\">");
            in_signature = true;
        }
        let (level, content) = if in_signature {
            (0, line)
        } else {
            quote_marks(line)
        };
        close_quotes(&mut html, &mut depth, level);
        while depth < level {
            html.push_str(match quotes.next() {
                Some(Direction::Rtl) => "<blockquote dir=\"rtl\">",
                Some(_) => "<blockquote dir=\"ltr\">",
                None => "<blockquote>",
            });
            depth += 1;
        }
        let rtl = directions.next_is_rtl(level, content);
        let own = get_base_direction(content) == Direction::Rtl;
        html.push_str(match (automatic && rtl != own, rtl) {
            (false, _) => "<div>",
            (true, true) => "<div dir=\"rtl\">",
            (true, false) => "<div dir=\"ltr\">",
        });
        if content.is_empty() {
            html.push_str("<br>");
        } else {
            push_linked(&mut html, content);
        }
        html.push_str("</div>");
    }
    close_quotes(&mut html, &mut depth, 0);
    if in_signature {
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    html
}

/// `text` as the reader shows it, but for the signature being set back, which
/// is our own doing and doesn't happen to a quoted one.
pub(crate) fn compared_document(text: &str) -> String {
    document(text, Look::default()).replacen(SIGNATURE_STYLE, "", 1)
}

/// `text`, escaped, with each web address and email address a link. An
/// address without a scheme links only when it starts with "www.", so names
/// such as "file.txt" stay text.
fn push_linked(html: &mut String, text: &str) {
    let mut copied = 0;
    for (range, href) in crate::text_links::links(text) {
        append_escaped(html, &text[copied..range.start]);
        html.push_str("<a href=\"");
        append_escaped(html, &href);
        html.push_str("\">");
        append_escaped(html, &text[range.clone()]);
        html.push_str("</a>");
        copied = range.end;
    }
    append_escaped(html, &text[copied..]);
}

struct Env {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    /// What showing a message again takes.
    static ENV: RefCell<Option<Env>> = const { RefCell::new(None) };
    /// How messages show when they open, and whether plain text is fixed
    /// width, from the settings.
    static SETTINGS: Cell<(MessageView, bool)> =
        const { Cell::new((MessageView::Original, false)) };
    /// The messages the user switched from the way messages show by
    /// default, for this session.
    static SWITCHED: RefCell<HashSet<i32>> = RefCell::new(HashSet::new());
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    ENV.set(Some(Env {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
    }));
}

/// Takes the reading settings, and says whether they changed.
fn set_settings(view: MessageView, fixed_width: bool) -> bool {
    SETTINGS.replace((view, fixed_width)) != (view, fixed_width)
}

/// Takes the reading settings, and shows the open messages again in their
/// light when they changed.
pub(crate) fn apply_settings(view: MessageView, fixed_width: bool) {
    if !set_settings(view, fixed_width) {
        return;
    }
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        let Some(app) = env.app.upgrade() else { return };
        crate::reader_host::for_each_reader(&app, |reader| {
            crate::reader_host::show_again(reader, &env.state, &env.runtime);
        });
    });
}

/// Switches the message `reader` shows between its plain text and its HTML.
pub(crate) fn switch_shown(reader: &ReaderRef) {
    switch(reader.email().get_message_id());
    ENV.with_borrow(|env| {
        let Some(env) = env else { return };
        crate::reader_host::show_again(reader, &env.state, &env.runtime);
    });
}

/// How plain text looks, as the settings have it.
pub(crate) fn look() -> Look {
    Look {
        fixed_width: SETTINGS.get().1,
        direction: BaseDirection::Auto,
    }
}

/// Whether `message` shows as plain text: mail without HTML always does,
/// and other mail when that's how messages show, unless the user switched it.
pub(crate) fn shows_plain(message: &MailMessage) -> bool {
    !message.html_part || ((SETTINGS.get().0 == MessageView::PlainText) != switched(message.id))
}

/// Whether `message` opens in Reader mode, as messages with HTML do when
/// that's how messages show.
pub(crate) fn opens_in_reader_mode(message: &MailMessage) -> bool {
    message.html_part && SETTINGS.get().0 == MessageView::Reader
}

/// Every message was deleted, and new ones get their numbers.
pub(crate) fn forget_messages() {
    SWITCHED.take();
}

fn switched(message_id: i32) -> bool {
    SWITCHED.with_borrow(|switched| switched.contains(&message_id))
}

/// Switches `message_id` between its plain text and its HTML.
fn switch(message_id: i32) {
    SWITCHED.with_borrow_mut(|switched| {
        if !switched.remove(&message_id) {
            switched.insert(message_id);
        }
    });
}

/// The document `message` shows when it shows as plain text: the text its
/// sender wrote, or else the text of its HTML. None while its body loads.
pub(crate) fn shown_html(message: &MailMessage) -> Option<String> {
    if !shows_plain(message) {
        return None;
    }
    let text = flectar_mail_core::mime::body_text(
        message
            .text
            .as_deref()
            .filter(|text| !text.trim().is_empty()),
        message.html.as_deref().filter(|_| message.html_part),
    )?;
    Some(document(&text, look()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(html: &str) -> &str {
        let start = html.find("<body").unwrap();
        let start = start + html[start..].find('>').unwrap() + 1;
        &html[start..html.rfind("</body>").unwrap()]
    }

    #[test]
    fn keeps_lines_and_escapes_them() {
        let html = document("Hi <team>,\n\n  a & b\n", Look::default());
        assert_eq!(
            body(&html),
            "<div>Hi &lt;team&gt;,</div><div><br></div><div>  a &amp; b</div>"
        );
        assert!(html.contains("<body class=\"plain\">"));
    }

    #[test]
    fn puts_each_quote_level_in_a_blockquote_without_its_marks() {
        let html = document(
            "On Monday, Pat wrote:\n> Hi\n> > Earlier\n>> Still earlier\n> Back\nMine",
            Look::default(),
        );
        assert_eq!(
            body(&html),
            "<div>On Monday, Pat wrote:</div>\
             <blockquote dir=\"ltr\"><div>Hi</div>\
             <blockquote dir=\"ltr\"><div>Earlier</div><div>Still earlier</div></blockquote>\
             <div>Back</div></blockquote>\
             <div>Mine</div>"
        );
        // Empty lines keep their place, at the edge of a quote too.
        let html = document("A\n> B\n>\n> > C\n\nD", Look::default());
        assert_eq!(
            body(&html),
            "<div>A</div><blockquote dir=\"ltr\"><div>B</div><div><br></div>\
             <blockquote dir=\"ltr\"><div>C</div></blockquote></blockquote>\
             <div><br></div><div>D</div>"
        );
        // Each level has its own bar color.
        assert!(html.contains("blockquote blockquote{border-color:#ad7fa8}"));
    }

    #[test]
    fn quote_bars_use_the_first_strong_text_at_their_own_depth() {
        let html = document(
            ">\n> 123!\n>> Hi\n> \u{2066}Ada\u{2069} مرحباً\n> Later\n>> 42\n\n> Ada שלום",
            Look::default(),
        );
        assert_eq!(
            body(&html),
            "<blockquote dir=\"rtl\"><div><br></div><div>123!</div>\
             <blockquote dir=\"ltr\"><div>Hi</div></blockquote>\
             <div>\u{2066}Ada\u{2069} مرحباً</div><div>Later</div>\
             <blockquote dir=\"ltr\"><div>42</div></blockquote></blockquote>\
             <div><br></div><blockquote dir=\"ltr\"><div>Ada שלום</div></blockquote>"
        );
    }

    #[test]
    fn a_wrapped_paragraph_keeps_the_direction_it_started_in() {
        // Filled up to 72 columns, as mail programs wrap what they send.
        let filled = |start: &str| format!("{start}{}", ".".repeat(72 - start.chars().count()));
        let (hebrew, english) = (filled("שלום"), filled("Hello"));
        let text = format!(
            "{hebrew}\nOutlook 2026\n2026.\nAda\n\n{english}\nשלום\n> {hebrew}\n> 12:30\n12:30"
        );
        assert_eq!(
            body(&document(&text, Look::default())),
            format!(
                "<div>{hebrew}</div><div dir=\"rtl\">Outlook 2026</div><div>2026.</div><div>Ada</div>\
                 <div><br></div><div>{english}</div><div dir=\"ltr\">שלום</div>\
                 <blockquote dir=\"rtl\"><div>{hebrew}</div><div dir=\"rtl\">12:30</div></blockquote>\
                 <div>12:30</div>"
            )
        );
        // A paragraph sent as one long line ends with it, and a chosen direction is for all.
        let long = format!("{hebrew}{hebrew}\nAda");
        assert!(!body(&document(&long, Look::default())).contains("dir="));
        let rtl = Look {
            direction: BaseDirection::Rtl,
            ..Look::default()
        };
        assert!(!body(&document(&text, rtl)).contains("dir="));
    }

    #[test]
    fn switching_to_plain_text_keeps_the_original_html() {
        let mut message = crate::mail::fixture_messages().remove(0);
        message.html = Some("<p dir=\"ltr\">مرحباً</p>".into());
        message.text = Some("مرحباً".into());
        assert!(shown_html(&message).is_none());
        switch(message.id);
        let plain = shown_html(&message).unwrap();
        switch(message.id);
        assert_eq!(plain, document("مرحباً", Look::default()));
        assert!(shown_html(&message).is_none());
        assert_eq!(message.html.as_deref(), Some("<p dir=\"ltr\">مرحباً</p>"));
    }

    #[test]
    fn sets_the_signature_apart() {
        let html = document("Thanks\n-- \nPat\n> not a quote", Look::default());
        assert_eq!(
            body(&html),
            "<div>Thanks</div><div class=\"signature\"><div>-- </div><div>Pat</div>\
             <div>&gt; not a quote</div></div>"
        );
    }

    #[test]
    fn links_web_and_email_addresses() {
        let html = document(
            "See https://example.com/a?b=1&c=2, www.example.org or (pat@example.com). Not file.txt.",
            Look::default(),
        );
        assert_eq!(
            body(&html),
            "<div>See <a href=\"https://example.com/a?b=1&amp;c=2\">https://example.com/a?b=1&amp;c=2</a>, \
             <a href=\"https://www.example.org\">www.example.org</a> or \
             (<a href=\"mailto:pat@example.com\">pat@example.com</a>). Not file.txt.</div>"
        );
        // Only web addresses link, whatever else is written as a link.
        let html = document("javascript:alert(1) ftp://example.com", Look::default());
        assert!(!html.contains("<a "), "{html}");
    }

    #[test]
    fn can_be_fixed_width_and_right_to_left() {
        let html = document(
            "שלום",
            Look {
                fixed_width: true,
                direction: BaseDirection::Rtl,
            },
        );
        assert!(html.contains("<body class=\"plain fixed\" dir=\"rtl\">"));
        assert!(html.contains("body.fixed{font-family:monospace,monospace}"));
    }
}
