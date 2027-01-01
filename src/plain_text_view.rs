//! Plain text as the reader shows it (#544): quote levels as bars beside
//! the quoted text, links that open, the signature set back, and a
//! fixed-width font if chosen. Also how messages show when they open, and
//! the ones the user switched from that.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use flectar_mail_core::mime::flowed::quote_marks;
use flectar_mail_core::models::MessageView;
use flectar_mail_core::repeated_text::ComparedText;
use parley::BaseDirection;
use slint::ComponentHandle;
use unicode_bidi::{BidiClass, Direction, bidi_class, get_base_direction};
use unicode_script::{Script, UnicodeScript};

use crate::email_document::{LineDirections, append_escaped, close_quotes, quote_directions};
use crate::mail::MailMessage;
use crate::reader_host::ReaderRef;
use crate::renderer::lines::LINES_ATTRIBUTE;
use crate::{AppWindow, InboxState};

/// The Usenet signature separator. The lines after it are the signature.
const SIGNATURE_SEPARATOR: &str = "-- ";
/// The bar color of each quote level, from the first. Deeper levels take
/// the last.
const LEVEL_COLORS: [&str; 5] = ["#729fcf", "#ad7fa8", "#8ae234", "#fcaf3e", "#e9b96e"];
/// Text in the font the message reads in, or in the fixed-width one, at the
/// same size: a plain `monospace` would make it smaller, as in browsers.
const STYLE: &str = "body{margin:0;padding:32px;line-height:1.6;color:#303348;\
font-family:Arial,sans-serif;white-space:pre-wrap;overflow-wrap:anywhere}\
body.fixed{font-family:monospace,monospace}\
blockquote{margin:.4em 0;padding-inline-start:1ex;border-inline-start:2px solid}";
const EMPTY_LINE: &str = "<div><br></div>";
/// Sets the signature back.
const SIGNATURE_STYLE: &str = ".signature{opacity:.6}";

/// How plain text looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) fixed_width: bool,
    pub(crate) direction: BaseDirection,
}

/// The most lines in one `div`, and the most bytes. A `div` is laid out at
/// once, and painted whole where any of it shows.
const MOST_LINES: usize = 32;
const MOST_BYTES: usize = 4096;

/// Which lines share a `div`.
#[derive(Clone, Copy)]
enum Lines<'a> {
    /// None do.
    Apart,
    /// Those that the engine lays out alike together and apart. A new one
    /// begins with the end that the message repeats, which the reader folds.
    Together { repeated: Option<&'a str> },
}

/// `text` as an HTML document for the reader. Its lines are in `div`s, where
/// they wrap with the window. An empty one at the edge of a `div` would have
/// no height in some engines, so it is a `div` of its own that holds a `br`.
/// A run of quoted lines goes in a `blockquote` for each level, without its
/// quote marks. Web and email addresses link.
pub(crate) fn document(text: &str, look: Look) -> String {
    write(text, look, Lines::Together { repeated: None })
}

fn write(text: &str, look: Look, lines: Lines) -> String {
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
    let (joins, repeated) = match lines {
        // Next to text from right to left, signs go to either side by the
        // lines around them.
        Lines::Together { repeated } if look.direction != BaseDirection::Rtl => {
            (true, repeated.and_then(|end| first_line_of(text, end)))
        }
        _ => (false, None),
    };
    let mut open = Joined::default();
    for (number, line) in text.lines().enumerate() {
        if !in_signature && line == SIGNATURE_SEPARATOR {
            open.close(&mut html);
            close_quotes(&mut html, &mut depth, 0);
            html.push_str("<div class=\"signature\">");
            in_signature = true;
        }
        let (level, content) = if in_signature {
            (0, line)
        } else {
            quote_marks(line)
        };
        if level != depth || repeated == Some(number) {
            open.close(&mut html);
        }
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
        if joins
            && !rtl
            && let Some(scripts) = LineScripts::of(content)
        {
            open.add(&mut html, content, scripts);
            continue;
        }
        open.close(&mut html);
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
    open.close(&mut html);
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
    write(text, Look::default(), Lines::Apart).replacen(SIGNATURE_STYLE, "", 1)
}

/// The same with a `div` for each line, to compare with.
#[cfg(test)]
pub(crate) fn document_apart(text: &str, look: Look) -> String {
    write(text, look, Lines::Apart)
}

/// The line of `text` that `end` begins with, the end of the message as the
/// core compares it. The reader finds it in the document the same way.
fn first_line_of(text: &str, end: &str) -> Option<usize> {
    let mut words = ComparedText::default();
    let mut starts = Vec::new();
    let mut in_signature = false;
    for (number, line) in text.lines().enumerate() {
        in_signature |= line == SIGNATURE_SEPARATOR;
        let content = if in_signature {
            line
        } else {
            quote_marks(line).1
        };
        words.end_line();
        starts.extend(words.push_text(content).map(|at| (at, number)));
    }
    let start = words.as_str().strip_suffix(end)?.len();
    let found = starts.binary_search_by_key(&start, |&(at, _)| at).ok()?;
    Some(starts[found].1)
}

/// The scripts of a line, by which the engine chooses its fonts. A sign or a
/// digit has none of its own and goes by the letter before it, or by the first
/// one of the text. A line end doesn't change that.
struct LineScripts {
    /// It begins with a letter.
    with_letter: bool,
    /// Those of its first and its last letter.
    letters: Option<(Script, Script)>,
}

impl LineScripts {
    /// Those of `line`, or none where the lines around it could change its
    /// order: the engine works out the directions of a `div` as those of one
    /// line, and text from right to left acts on the signs near it.
    fn of(line: &str) -> Option<Self> {
        let mut scripts = Self {
            with_letter: false,
            letters: None,
        };
        for (at, c) in line.char_indices() {
            let known = match c {
                '\t' | ' '..='~' => true,
                _ => matches!(
                    bidi_class(c),
                    BidiClass::L
                        | BidiClass::EN
                        | BidiClass::ES
                        | BidiClass::ET
                        | BidiClass::CS
                        | BidiClass::NSM
                        | BidiClass::BN
                        | BidiClass::WS
                        | BidiClass::ON
                ),
            };
            // The parser reads a carriage return as a line end.
            if !known || c == '\r' {
                return None;
            }
            let script = c.script();
            if !matches!(script, Script::Common | Script::Inherited | Script::Unknown) {
                scripts.with_letter |= at == 0;
                let (first, _) = scripts.letters.unwrap_or((script, script));
                scripts.letters = Some((first, script));
            }
        }
        Some(scripts)
    }
}

/// The lines for the next `div`.
#[derive(Default)]
struct Joined<'a> {
    lines: Vec<&'a str>,
    bytes: usize,
    /// The script of the last letter, or none before the first one.
    script: Option<Script>,
}

impl<'a> Joined<'a> {
    fn add(&mut self, html: &mut String, line: &'a str, scripts: LineScripts) {
        // Without a letter all signs go by Latin.
        let before = self.script.unwrap_or(Script::Latin);
        let first = scripts.letters.map_or(Script::Latin, |(first, _)| first);
        // Signs at the start of this line go by the lines before it, and in
        // lines without a letter by this one.
        let alike = first == before || scripts.with_letter && self.script.is_some();
        if self.lines.len() == MOST_LINES || self.bytes + line.len() > MOST_BYTES || !alike {
            self.close(html);
        }
        if line.is_empty() && self.lines.is_empty() {
            html.push_str(EMPTY_LINE);
            return;
        }
        self.lines.push(line);
        self.bytes += line.len();
        self.script = scripts.letters.map(|(_, last)| last).or(self.script);
    }

    fn close(&mut self, html: &mut String) {
        let full = self.lines.iter().rposition(|line| !line.is_empty());
        let full = full.map_or(0, |last| last + 1);
        for (number, line) in self.lines[..full].iter().enumerate() {
            match number {
                0 if full == 1 => html.push_str("<div>"),
                0 => {
                    html.push_str("<div ");
                    html.push_str(LINES_ATTRIBUTE);
                    html.push('>');
                }
                _ => html.push('\n'),
            }
            push_linked(html, line);
        }
        if full > 0 {
            html.push_str("</div>");
        }
        for _ in full..self.lines.len() {
            html.push_str(EMPTY_LINE);
        }
        *self = Self::default();
    }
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
/// `repeated` is the end of it that the reader may fold.
pub(crate) fn shown_html(message: &MailMessage, repeated: Option<&str>) -> Option<String> {
    if !shows_plain(message) {
        return None;
    }
    let text = flectar_mail_core::mime::body_text(
        message
            .text
            .as_deref()
            .filter(|text| !text.trim().is_empty()),
        message
            .html
            .as_ref()
            .filter(|_| message.html_part)
            .map(|page| &**page.short()),
    )?;
    Some(write(&text, look(), Lines::Together { repeated }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email_document::{Pictures, PrintedPage, export_html, print_html};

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
            "<div data-lines>Hi &lt;team&gt;,\n\n  a &amp; b</div>"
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
             <blockquote dir=\"ltr\"><div data-lines>Earlier\nStill earlier</div></blockquote>\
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
                "<div>{hebrew}</div><div dir=\"rtl\">Outlook 2026</div>\
                 <div data-lines>2026.\nAda\n\n{english}</div><div dir=\"ltr\">שלום</div>\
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
    fn lines_join_only_where_that_changes_nothing() {
        let joined = |text: &str| body(&document(text, Look::default())).to_owned();
        // An empty line at an edge is a block of its own.
        assert_eq!(
            joined("\n\nA\n\nB\n\n"),
            "<div><br></div><div><br></div><div data-lines>A\n\nB</div><div><br></div>"
        );
        // Signs go by the letters before them, which choose their font.
        assert_eq!(
            joined("漢字\n漢\n- 2\n- 漢\nA\n- 3"),
            "<div data-lines>漢字\n漢</div><div>- 2</div>\
             <div data-lines>- 漢\nA\n- 3</div>"
        );
        // Text from right to left turns the signs near it.
        assert_eq!(
            joined("A\nHello שלום\n12 - 3\nB"),
            "<div>A</div><div>Hello שלום</div><div data-lines>12 - 3\nB</div>"
        );
        let rtl = Look {
            direction: BaseDirection::Rtl,
            ..Look::default()
        };
        assert_eq!(body(&document("A\n- B", rtl)), "<div>A</div><div>- B</div>");
        // Neither too many lines nor too long ones.
        let text = "a\n".repeat(MOST_LINES * 2 + 1);
        assert_eq!(joined(&text).matches("<div data-lines>").count(), 2);
        let long = format!("{}\n", "a".repeat(MOST_BYTES / 2 + 1)).repeat(3);
        assert!(!joined(&long).contains("data-lines"));
        assert!(!body(&compared_document("A\nB")).contains("data-lines"));
    }

    #[test]
    fn a_repeated_end_begins_a_block() {
        let text = "Yes\nfine\n> Hi\nPat: hello\n“there”\nyou";
        let shown = |end| write(text, Look::default(), Lines::Together { repeated: end });
        assert_eq!(first_line_of(text, "hello \"there\" you"), None);
        assert_eq!(first_line_of(text, "\"there\" you"), Some(4));
        assert_eq!(first_line_of(text, "other"), None);
        assert_eq!(
            body(&shown(Some("\"there\" you"))),
            "<div data-lines>Yes\nfine</div><blockquote dir=\"ltr\"><div>Hi</div></blockquote>\
             <div>Pat: hello</div><div data-lines>“there”\nyou</div>"
        );
    }

    #[test]
    fn switching_to_plain_text_keeps_the_original_html() {
        let mut message = crate::mail::fixture_messages().remove(0);
        message.html = Some("<p dir=\"ltr\">مرحباً</p>".into());
        message.text = Some("مرحباً".into());
        assert!(shown_html(&message, None).is_none());
        switch(message.id);
        let plain = shown_html(&message, None).unwrap();
        switch(message.id);
        assert_eq!(plain, document("مرحباً", Look::default()));
        assert!(shown_html(&message, None).is_none());
        assert_eq!(
            &**message.html.as_ref().unwrap().short(),
            "<p dir=\"ltr\">مرحباً</p>"
        );
    }

    #[test]
    fn sets_the_signature_apart() {
        let html = document("Thanks\n-- \nPat\n> not a quote", Look::default());
        assert_eq!(
            body(&html),
            "<div>Thanks</div><div class=\"signature\"><div data-lines>-- \nPat\n\
             &gt; not a quote</div></div>"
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

    /// The line ends in a shared `div` stay on paper and in a browser.
    #[test]
    fn keeps_its_lines_when_printed_and_exported() {
        let html = document("One\n\n  <two>\nthree", Look::default());
        let printed = print_html(
            &html,
            PrintedPage {
                title: "",
                head: "",
                pictures: Pictures::new(),
            },
        );
        for page in [printed, export_html(&html)] {
            assert!(
                page.contains(">One\n\n  &lt;two&gt;\nthree</div>"),
                "{page}"
            );
            assert!(page.contains("white-space:pre-wrap"), "{page}");
        }
    }
}
