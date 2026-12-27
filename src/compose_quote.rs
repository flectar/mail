//! The original message a reply or forward carries below what the user
//! writes. It stays out of the editor: the composer shows it read-only, as
//! the reader draws it, and sends it as HTML with a plain-text alternative.

use crate::email_document::{
    LineDirections, MAX_DEPTH, append_escaped, close_quotes, open_quote, quote_directions,
    quoted_body,
};
use crate::rich_compose::QUOTE_MARKER;
use flectar_mail_core::mime::flowed::quote_marks;
use std::sync::Arc;
use unicode_bidi::Direction;

/// Marks the quote this composer appended, so a reopened draft finds it.
const QUOTE_CLASS: &str = "flectar-quote";
const FORWARD_CLASS: &str = "flectar-forward";
/// Keeps a blank line between what the user wrote and the quote.
const SEPARATOR: &str = "<br>";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ComposeQuote {
    /// Forwarded rather than answered.
    pub(crate) forward: bool,
    /// What follows the user's text in the plain-text part, and what
    /// "Edit as text" puts in the editor.
    pub(crate) plain: String,
    /// What follows the user's text in the HTML part. With the pictures of the
    /// original in it, it can take many megabytes, so there is one of it for
    /// what is sent, what is kept meanwhile and what the composer shows.
    pub(crate) html: Arc<str>,
}

impl ComposeQuote {
    /// A reply quoting `text`, or `html` when the original has an HTML part.
    /// `attribution` is the "On …, X wrote:" line. Each line takes one more
    /// `>`, with no space between the marks, as format=flowed reads quote
    /// levels (RFC 3676 section 4.5).
    pub(crate) fn reply(attribution: &str, text: &str, html: Option<&str>) -> Self {
        let text = text.trim_end();
        let mut plain = String::with_capacity(attribution.len() + text.len() + 64);
        plain.push_str(attribution);
        for line in text.lines() {
            let (depth, content) = quote_marks(line);
            plain.push('\n');
            plain.extend(std::iter::repeat_n('>', depth + 1));
            if !content.is_empty() {
                plain.push(' ');
                plain.push_str(content);
            }
        }
        let mut block = format!("<div class=\"{QUOTE_CLASS}\"><div dir=\"auto\">");
        append_escaped(&mut block, attribution);
        block.push_str("<br></div>");
        append_original(&mut block, text, html, true);
        block.push_str("</div>");
        Self {
            forward: false,
            plain,
            html: block.into(),
        }
    }

    /// A forward of `text` or `html` under the forwarded message's header
    /// lines, the first being its "Forwarded message" rule.
    pub(crate) fn forward(header: &[String], text: &str, html: Option<&str>) -> Self {
        let text = text.trim_end();
        let mut plain = header.join("\n");
        plain.push_str("\n\n");
        plain.push_str(text);
        let mut block = format!("<div class=\"{QUOTE_CLASS} {FORWARD_CLASS}\">");
        for line in header {
            block.push_str("<div dir=\"auto\">");
            append_escaped(&mut block, line);
            block.push_str("</div>");
        }
        block.push_str("<br>");
        append_original(&mut block, text, html, false);
        block.push_str("</div>");
        Self {
            forward: true,
            plain,
            html: block.into(),
        }
    }

    /// The quote a draft of another app ends with. The line above it that says whose words
    /// they are is the user's text.
    pub(crate) fn of_draft(html: &str, plain: String) -> Self {
        Self {
            forward: false,
            plain,
            html: format!("<div class=\"{QUOTE_CLASS}\">{html}</div>").into(),
        }
    }

    /// The quote as the editor shows it once the user edits it. A reply's
    /// original becomes a quote block under its attribution line.
    pub(crate) fn editable_text(&self) -> String {
        if self.forward {
            return self.plain.clone();
        }
        let mut text = String::with_capacity(self.plain.len() + 64);
        for (index, line) in self.plain.lines().enumerate() {
            if index == 0 {
                // The attribution, unless the quote has none.
                if !line.starts_with('>') {
                    text.push_str(line);
                    continue;
                }
            } else {
                text.push('\n');
            }
            text.push_str(QUOTE_MARKER);
            text.push_str(
                line.strip_prefix("> ")
                    .or_else(|| line.strip_prefix('>'))
                    .unwrap_or(line),
            );
        }
        text
    }

    /// The message's plain-text and HTML parts with the quote below what
    /// the user wrote. `html` is `None` when they wrote nothing.
    pub(crate) fn below(&self, text: &str, html: Option<String>) -> (String, String) {
        let text = text.trim_end_matches(['\r', '\n']);
        let plain = if text.trim().is_empty() {
            self.plain.clone()
        } else {
            format!("{text}\n\n{}", self.plain)
        };
        let html = match html {
            Some(own) => format!("{own}{SEPARATOR}{}", self.html),
            None => self.html.to_string(),
        };
        (plain, html)
    }

    /// The quote of a saved draft, as [`Self::below`] wrote it. `text` is
    /// the draft's plain-text part; `reopen` loads what the user wrote from
    /// its HTML and returns how much of `text` that covers. The rest of
    /// `text` is the quote's.
    pub(crate) fn split_saved<'a>(
        html: &'a str,
        text: &str,
        reopen: impl FnOnce(&'a str) -> Option<usize>,
    ) -> Option<Self> {
        let start = quote_start(html)?;
        let (own, block) = html.split_at(start);
        let own = own.strip_suffix(SEPARATOR).unwrap_or(own);
        let written = reopen(own)?;
        let plain = text
            .get(written..)
            .map(|rest| rest.trim_start_matches(['\r', '\n']).to_owned())
            .filter(|rest| !rest.is_empty())
            .unwrap_or_else(|| crate::email_document::fallback(block));
        let forward = block[..block.find('>').unwrap_or(block.len())].contains(FORWARD_CLASS);
        Some(Self {
            forward,
            plain,
            html: block.into(),
        })
    }
}

/// `text` without its signature: the Usenet separator line "-- " and all
/// that follows, which a reply leaves out of what it quotes. A quoted
/// separator belongs to an earlier message and stays.
pub(crate) fn without_signature(text: &str) -> &str {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        if content.strip_suffix('\r').unwrap_or(content) == "-- " {
            return text[..offset].trim_end();
        }
        offset += line.len();
    }
    text
}

/// Where the quote block starts, if the HTML ends with one.
fn quote_start(html: &str) -> Option<usize> {
    let mut search = 0;
    while let Some(found) = html[search..].find("<div") {
        let start = search + found;
        let tag_end = html[start..]
            .find('>')
            .map_or(html.len(), |end| start + end);
        let tag = &html[start..tag_end];
        if tag.split(['"', '\'']).any(|value| {
            value
                .split_ascii_whitespace()
                .any(|class| class == QUOTE_CLASS)
        }) && tag.contains("class=")
        {
            // Another client may have added text below the quote, which
            // would turn read-only with it, so such a draft isn't split.
            return block_end(html, start)
                .filter(|&end| ends_the_message(&html[end..]))
                .map(|_| start);
        }
        search = start + 4;
    }
    None
}

/// Just past the `</div>` that closes the `<div>` opening at `start`.
fn block_end(html: &str, start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = start;
    loop {
        let open = html[at..].find("<div").map(|found| at + found);
        let close = html[at..].find("</div>").map(|found| at + found);
        match (open, close) {
            (Some(open), Some(close)) if open < close => {
                depth += 1;
                at = open + "<div".len();
            }
            (_, Some(close)) => {
                depth = depth.checked_sub(1)?;
                at = close + "</div>".len();
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => return None,
        }
    }
}

/// Whether `rest` holds nothing but the document's closing tags.
fn ends_the_message(rest: &str) -> bool {
    let mut rest = rest.trim_start();
    while !rest.is_empty() {
        let Some(tag) = ["</body>", "</html>"].into_iter().find(|tag| {
            rest.get(..tag.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(tag))
        }) else {
            return false;
        };
        rest = rest[tag.len()..].trim_start();
    }
    true
}

/// The quotes a plain-text original can open and close again.
const MAX_QUOTES: usize = 10_000;

fn append_original(block: &mut String, text: &str, html: Option<&str>, reply: bool) {
    if let Some(body) = html
        .map(quoted_body)
        .filter(|body| !body.html.trim().is_empty())
    {
        // With the tags around it, so that a large one is written only once.
        block.reserve(body.html.len() + 1024);
        if reply {
            open_quote(block, body.rtl);
        }
        block.push_str(&body.html);
        if reply {
            block.push_str("</blockquote>");
        }
        return;
    }

    // The reply adds one level. A forward leaves existing levels alone.
    // Keep an excessive run of '>' as text instead of expanding a few
    // bytes into enough nested markup to exceed the reader's depth limit,
    // and all of them once there are more quotes than in any conversation.
    let outer = usize::from(reply);
    let (mut open, mut quotes) = (0, 0);
    let lines = text.lines().map(move |line| {
        let (depth, content) = quote_marks(line);
        let level = depth + outer;
        let more = level.saturating_sub(open);
        if level + 4 > MAX_DEPTH || quotes + more > MAX_QUOTES {
            open = outer;
            return (outer, line);
        }
        (open, quotes) = (level, quotes + more);
        (level, content)
    });
    let mut directions = quote_directions(lines.clone()).into_iter();
    let mut line_directions = LineDirections::default();
    let mut depth = 0;
    for (level, content) in lines {
        close_quotes(block, &mut depth, level);
        while depth < level {
            open_quote(block, directions.next() == Some(Direction::Rtl));
            depth += 1;
        }
        // A line keeps its own direction even in an opposite-direction quote.
        block.push_str(if line_directions.next_is_rtl(level, content) {
            r#"<div dir="rtl">"#
        } else {
            r#"<div dir="ltr">"#
        });
        if content.is_empty() {
            block.push_str("<br>");
        } else {
            append_plain_line(block, content);
        }
        block.push_str("</div>");
    }
    close_quotes(block, &mut depth, 0);
}

/// A line of a plain-text original, keeping its indentation and spacing,
/// as the reader shows it: spaces HTML would collapse, at the start, after
/// another space or at the end, become no-break spaces, a tab four of them.
fn append_plain_line(block: &mut String, line: &str) {
    let mut after_space = true;
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\t' => block.push_str("&nbsp;&nbsp;&nbsp;&nbsp;"),
            ' ' if after_space || characters.peek().is_none() => block.push_str("&nbsp;"),
            '&' => block.push_str("&amp;"),
            '<' => block.push_str("&lt;"),
            '>' => block.push_str("&gt;"),
            '"' => block.push_str("&quot;"),
            other => block.push(other),
        }
        after_space = matches!(character, ' ' | '\t');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rich_compose::{HtmlPurpose, ParagraphDirection};

    #[test]
    fn a_forward_keeps_the_images_of_the_original() {
        let original = "<p>Look <img src=\"data:image/png;base64,iVBORw0KGgo=\" alt=\"Logo\" width=\"20\"></p>";
        let quote = ComposeQuote::forward(
            &["From: Jamie".to_owned()],
            "Look [image: Logo]",
            Some(original),
        );
        assert!(
            quote.html.contains(
                "<img src=\"data:image/png;base64,iVBORw0KGgo=\" alt=\"Logo\" width=\"20\">"
            ),
            "{}",
            quote.html
        );
        let (_, html) = quote.below("FYI", Some("<div>FYI</div>".to_owned()));
        assert!(html.contains("data:image/png;base64,iVBORw0KGgo="));
    }

    #[test]
    fn a_reply_quotes_the_original_html_under_its_attribution() {
        let quote = ComposeQuote::reply(
            "On Mon, Maya <maya@example.com> wrote:",
            "First line\nSecond line\n",
            Some(
                "<html><head><style>p{}</style></head><body><p>First <b>line</b></p></body></html>",
            ),
        );
        assert!(!quote.forward);
        assert_eq!(
            quote.plain,
            "On Mon, Maya <maya@example.com> wrote:\n> First line\n> Second line"
        );
        assert_eq!(
            &*quote.html,
            "<div class=\"flectar-quote\"><div dir=\"auto\">On Mon, Maya &lt;maya@example.com&gt; wrote:<br></div>\
             <blockquote type=\"cite\" dir=\"ltr\" style=\"margin:0 0 0 .8ex;border-left:1px solid #ccc;padding-left:1ex\">\
             <p>First <b>line</b></p></blockquote></div>"
        );
    }

    #[test]
    fn nested_quotes_take_one_more_mark_without_spaces() {
        let quote = ComposeQuote::reply(
            "Maya wrote:",
            "Sure\n\n> Earlier\n> > Older, spaced\n>> Older\n  indented",
            None,
        );
        assert_eq!(
            quote.plain,
            "Maya wrote:\n> Sure\n>\n>> Earlier\n>>> Older, spaced\n>>> Older\n>   indented"
        );
    }

    #[test]
    fn a_reply_leaves_the_signature_out() {
        assert_eq!(
            without_signature("Thanks\n\n-- \nMaya\nBuild team\n"),
            "Thanks"
        );
        assert_eq!(without_signature("Thanks\r\n-- \r\nMaya"), "Thanks");
        // A quoted signature, and dashes that aren't the separator, stay.
        assert_eq!(
            without_signature("Hi\n> -- \n> Pat\n--\nbye"),
            "Hi\n> -- \n> Pat\n--\nbye"
        );
    }

    #[test]
    fn plain_text_originals_are_quoted_line_by_line() {
        let quote = ComposeQuote::reply("Maya wrote:", "a < b\n\nc", None);
        assert!(
            quote
                .html
                .ends_with("<div dir=\"ltr\">a &lt; b</div><div dir=\"ltr\"><br></div><div dir=\"ltr\">c</div></blockquote></div>")
        );
        // Indentation and runs of spaces show as the reader shows them.
        let spaced = ComposeQuote::reply("Maya wrote:", "  indented\tcode  x \nend", None);
        assert!(spaced.html.ends_with(
            "<div dir=\"ltr\">&nbsp;&nbsp;indented&nbsp;&nbsp;&nbsp;&nbsp;code &nbsp;x&nbsp;</div>\
             <div dir=\"ltr\">end</div></blockquote></div>"
        ));
        let forward = ComposeQuote::forward(
            &[
                "---------- Forwarded message ----------".to_owned(),
                "From: Maya <maya@example.com>".to_owned(),
            ],
            "Body",
            Some("<p>Body</p>"),
        );
        assert!(forward.forward);
        assert_eq!(
            forward.plain,
            "---------- Forwarded message ----------\nFrom: Maya <maya@example.com>\n\nBody"
        );
        assert_eq!(
            &*forward.html,
            "<div class=\"flectar-quote flectar-forward\"><div dir=\"auto\">---------- Forwarded message ----------</div>\
             <div dir=\"auto\">From: Maya &lt;maya@example.com&gt;</div><br><p>Body</p></div>"
        );
    }

    #[test]
    fn a_plain_reply_keeps_quote_levels_and_paragraph_directions_independent() {
        let quote = ComposeQuote::reply("Maya wrote:", "> Earlier\nשלום\nEnglish\n> مرحبا", None);
        assert_eq!(
            quote.plain,
            "Maya wrote:\n>> Earlier\n> שלום\n> English\n>> مرحبا"
        );
        assert_eq!(
            quote.editable_text(),
            "Maya wrote:\n│ > Earlier\n│ שלום\n│ English\n│ > مرحبا"
        );
        let right = r#"<blockquote type="cite" dir="rtl" style="margin:0 .8ex 0 0;border-right:1px solid #ccc;padding-right:1ex">"#;
        let left = r#"<blockquote type="cite" dir="ltr" style="margin:0 0 0 .8ex;border-left:1px solid #ccc;padding-left:1ex">"#;
        assert!(
            quote.html.ends_with(&format!(
                "{right}{left}<div dir=\"ltr\">Earlier</div></blockquote>\
             <div dir=\"rtl\">שלום</div><div dir=\"ltr\">English</div>\
             {right}<div dir=\"rtl\">مرحبا</div></blockquote></blockquote></div>"
            )),
            "{}",
            quote.html
        );
        let forward = ComposeQuote::forward(&["From: Maya".into()], "Hello\n> שלום", None);
        assert!(forward.html.ends_with(&format!(
            "<div dir=\"ltr\">Hello</div>{right}<div dir=\"rtl\">שלום</div></blockquote></div>"
        )));
        let deep = format!("{} text", ">".repeat(MAX_DEPTH));
        let quote = ComposeQuote::reply("Maya wrote:", &deep, None);
        assert_eq!(quote.html.matches("<blockquote").count(), 1);
        assert!(quote.html.contains(&"&gt;".repeat(MAX_DEPTH)));
        // One that never settles on a depth can't grow the reply a hundredfold.
        let restless = format!("{}\nHi\n", ">".repeat(80)).repeat(5_000);
        let quote = ComposeQuote::reply("Maya wrote:", &restless, None);
        assert!(quote.html.matches("<blockquote").count() <= MAX_QUOTES);
        assert_eq!(quote.html.matches("Hi").count(), 5_000);
        assert!(quote.html.len() < 10 * restless.len());
    }

    #[test]
    fn a_reply_and_its_forward_reopen_with_their_own_directions() {
        use crate::rich_compose::RichComposeDocument;
        let quote = ComposeQuote::reply(
            "Maya wrote:",
            "مرحبا\n> Earlier",
            Some(
                "<html dir=rtl><body><p>مرحبا</p><blockquote dir=ltr>Earlier</blockquote></body></html>",
            ),
        );
        assert!(
            quote
                .html
                .contains(r#"<div dir="auto">Maya wrote:<br></div>"#)
        );
        assert!(
            quote
                .html
                .contains("border-right:1px solid #ccc;padding-right:1ex")
        );
        assert!(quote.html.contains(
            r#"<div dir="rtl"><p>مرحبا</p><blockquote dir="ltr">Earlier</blockquote></div>"#
        ));
        let mut written = RichComposeDocument::default();
        let reply = "תודה\nSee you";
        let last = reply.len() as i32;
        written.load(reply, 0, 0);
        written.format("direction:rtl", reply, last, last);
        let (text, html) = quote.below(
            written.text(),
            written.body_html_with(HtmlPurpose::Editable, true, None, |_| None),
        );
        assert!(html.starts_with(r#"<div dir="auto">תודה</div><div dir="rtl">See you</div><br>"#));
        let mut reopened = RichComposeDocument::default();
        let saved =
            ComposeQuote::split_saved(&html, &text, |own| reopened.load_html_start(own, &text))
                .unwrap();
        assert_eq!(reopened.text(), written.text());
        assert_eq!(reopened.body_html(), written.body_html());
        assert_eq!(saved, quote);

        let sanitized = flectar_mail_core::mime::sanitize_html(&html);
        let saved = ComposeQuote::split_saved(&sanitized, &text, |own| {
            reopened.load_html_start(own, &text)
        })
        .unwrap();
        assert_eq!(reopened.body_html(), written.body_html());
        assert_eq!(saved.plain, quote.plain);
        assert_eq!(
            reopened.paragraph_style(0).direction,
            ParagraphDirection::Auto
        );
        assert_eq!(
            reopened.paragraph_style(last as usize).direction,
            ParagraphDirection::Rtl
        );
        let sent = reopened
            .body_html_with(HtmlPurpose::Outgoing, true, None, |_| None)
            .unwrap();
        assert_eq!(
            sent,
            r#"<div dir="rtl">תודה</div><div dir="rtl">See you</div>"#
        );
        assert!(saved.html.contains(r#"<div dir="auto">Maya wrote:"#));
        assert!(saved.html.contains(r#"<div dir="rtl"><p>مرحبا</p>"#));
        assert!(saved.html.contains("border-right:"));

        let forward =
            ComposeQuote::forward(&["הודעה".into(), "From: Maya".into()], &text, Some(&html));
        assert!(
            forward
                .html
                .contains(r#"<div dir="auto">הודעה</div><div dir="auto">From: Maya</div><br>"#)
        );
        assert_eq!(forward.html.matches("border-right").count(), 1);
        assert!(forward.html.contains(&*quote.html));
        let (text, html) = forward.below("FYI", Some("<div>FYI</div>".into()));
        assert_eq!(
            ComposeQuote::split_saved(&html, &text, |own| reopened.load_html_start(own, &text)),
            Some(forward)
        );
    }

    #[test]
    fn edited_quotes_become_quote_blocks_under_the_attribution() {
        let reply = ComposeQuote::reply("Maya wrote:", "First\n\n> earlier", None);
        assert_eq!(
            reply.editable_text(),
            "Maya wrote:\n│ First\n│ \n│ > earlier"
        );
        let forward = ComposeQuote::forward(&["Forwarded".to_owned()], "Body", None);
        assert_eq!(forward.editable_text(), forward.plain);
    }

    #[test]
    fn a_reply_kept_as_it_was_sent_splits_into_the_users_text_and_its_quote() {
        // Undo, or a send that failed, keeps a reply as it was sent: what the user wrote reads
        // as plain text there, with its link's address written out.
        let quote = ComposeQuote::reply("Maya wrote:", "Original", Some("<p>Original</p>"));
        let mut written = crate::rich_compose::RichComposeDocument::default();
        written.load("Thanks for the plan.", 0, 0);
        let plan = "Thanks for the ".len() as i32;
        let source = written.text().to_owned();
        written.set_link("https://example.org/plan", &source, plan, plan + 4);
        let (text, html) = quote.below(
            &written.plain_text(),
            written.body_html_with(HtmlPurpose::Outgoing, true, None, |_| None),
        );
        let text = crate::rich_compose::with_plain_text_quotes(&text);
        assert!(
            text.starts_with("Thanks for the plan <https://example.org/plan>.\n\n"),
            "{text}"
        );

        let mut document = crate::rich_compose::RichComposeDocument::default();
        let saved =
            ComposeQuote::split_saved(&html, &text, |own| document.load_html_start(own, &text))
                .unwrap();
        assert_eq!(document.text(), written.text());
        assert_eq!(document.body_html(), written.body_html());
        assert_eq!(saved, quote);
    }

    #[test]
    fn a_saved_draft_splits_into_the_users_text_and_its_quote() {
        let quote = ComposeQuote::reply("Maya wrote:", "Original", Some("<p>Original</p>"));
        let (text, html) = quote.below("Thanks!\n", Some("<div>Thanks!</div>".to_owned()));
        assert_eq!(text, format!("Thanks!\n\n{}", quote.plain));
        let saved = ComposeQuote::split_saved(&html, &text, |own| {
            assert_eq!(own, "<div>Thanks!</div>");
            Some("Thanks!".len())
        })
        .unwrap();
        assert_eq!(saved, quote);

        // The editor reopens what the user wrote from its own HTML.
        let mut document = crate::rich_compose::RichComposeDocument::default();
        let saved =
            ComposeQuote::split_saved(&html, &text, |own| document.load_html_start(own, &text))
                .unwrap();
        assert_eq!(document.text(), "Thanks!");
        assert_eq!(saved, quote);

        // Blank lines the user left at the end, and a tab, reopen too.
        let mut written = crate::rich_compose::RichComposeDocument::default();
        written.load("Qty:\t3\n\n\n", 0, 0);
        let (text, html) = quote.below(
            written.text(),
            written.body_html_with(HtmlPurpose::Editable, true, None, |_| None),
        );
        assert_eq!(text, format!("Qty:\t3\n\n{}", quote.plain));
        let saved =
            ComposeQuote::split_saved(&html, &text, |own| document.load_html_start(own, &text))
                .unwrap();
        assert_eq!(document.text(), "Qty:\t3");
        assert_eq!(saved, quote);

        // A reply with nothing written yet is only the quote.
        let (only_text, only_html) = quote.below("", None);
        assert_eq!((&*only_text, &*only_html), (&*quote.plain, &*quote.html));
        let saved = ComposeQuote::split_saved(&only_html, &only_text, |own| {
            assert_eq!(own, "");
            Some(0)
        })
        .unwrap();
        assert_eq!(saved, quote);

        // An alignment and a direction can be chosen before anything is written.
        for blank in ["", "\n", " \n "] {
            let mut written = crate::rich_compose::RichComposeDocument::default();
            written.load(blank, 0, 0);
            written.format("align:center", blank, 0, 0);
            written.format("direction:rtl", blank, 0, 0);
            let (text, html) = quote.below(
                written.text(),
                written.body_html_with(HtmlPurpose::Editable, true, None, |_| None),
            );
            assert_eq!(text, quote.plain);
            assert_ne!(html, *quote.html);
            let saved =
                ComposeQuote::split_saved(&html, &text, |own| document.load_html_start(own, &text))
                    .unwrap();
            assert_eq!(saved, quote, "{blank:?}");
            assert_eq!(document.text(), "");
            assert_eq!(document.paragraph_style(0), written.paragraph_style(0));
        }

        // A server's sanitized copy keeps the class among other attributes.
        let served = html.replace(
            "<div class=\"flectar-quote\">",
            "<div style=\"x\" class=\"flectar-quote\">",
        );
        assert!(ComposeQuote::split_saved(&served, &text, |_| Some("Thanks!".len())).is_some());
        let wrapped = format!("<html><body>{html}\r\n</body>\n</html>\n");
        assert!(ComposeQuote::split_saved(&wrapped, &text, |_| Some("Thanks!".len())).is_some());
        // Text another client added below the quote keeps the draft whole,
        // so none of it turns read-only.
        let continued = format!("{html}<div>Added on the phone</div>");
        assert!(ComposeQuote::split_saved(&continued, &text, |_| Some(0)).is_none());
        let unclosed = html.trim_end_matches("</div>");
        assert!(ComposeQuote::split_saved(unclosed, &text, |_| Some(0)).is_none());
        // Without the marker, or once the user's part can't be read back,
        // the draft reopens as before.
        assert!(ComposeQuote::split_saved("<div>Thanks!</div>", &text, |_| Some(0)).is_none());
        assert!(ComposeQuote::split_saved(&html, &text, |_| None).is_none());
        assert!(
            ComposeQuote::split_saved("<div class=\"flectar-quoted\">x</div>", "x", |_| Some(0))
                .is_none()
        );
    }
}
