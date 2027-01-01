//! The text of HTML mail, as previews, search, rules and plain-text views
//! read it.
//!
//! The HTML goes through the HTML tokenizer the sanitizer's parser uses, so
//! tags, comments and character references read as a browser reads them.
//! Its text comes out the way other mail clients make it (Thunderbird's
//! `nsPlainTextSerializer`, Geary's `Util.Html.html_to_text`, mail-parser
//! 1.0's `html_to_text`): what a reader never sees, the head, style sheets,
//! scripts and templates, is left out; a block such as a paragraph, a list
//! item or a table row ends its line, and so does `<br>`; table cells are
//! kept apart by a space; and HTML's runs of white space become one space,
//! except in preformatted text.

use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer,
};
use html5ever::{LocalName, local_name};
use std::cell::{Cell, RefCell};

/// The text of `html`, a line for each block.
pub(crate) fn html_to_text(html: &str) -> String {
    render(html, false, usize::MAX, false)
}

/// Calendar DESCRIPTION keeps the information in lists and named links too.
pub(crate) fn html_description(html: &str) -> String {
    render(html, true, usize::MAX, false)
}

/// Read past leading markup, stopping when there is more visible text than
/// fits. The caller clips the last chunk at a character boundary.
#[cfg(desktop)]
pub(crate) fn html_description_prefix(html: &str, limit: usize, omit_legacy: bool) -> String {
    render(html, true, limit, omit_legacy)
}

/// Whether a calendar DESCRIPTION, plain text in iCalendar (RFC 5545
/// section 3.8.1.5), holds HTML instead, as Google Calendar writes it with
/// no alternative plain text: the end of a formatting or structure element,
/// a line break or a character reference. Text with a `<` in it, as in
/// "a < b" or an address in angle brackets, stays plain, and so does an
/// element that is only opened, as in "use <b> for bold".
pub(crate) fn description_is_html(text: &str) -> bool {
    (text.contains('&') && has_reference(text)) || (text.contains('<') && has_markup(text))
}

/// Whether `text` has a character reference that only HTML would write:
/// one of the escapes of markup characters, or a numeric one.
fn has_reference(text: &str) -> bool {
    text.match_indices('&').any(|(at, _)| {
        let rest = &text[at + 1..];
        // The longest reference this looks for has 8 bytes before its `;`,
        // so the search stops there, whatever follows.
        let Some(end) = rest.bytes().take(9).position(|b| b == b';') else {
            return false;
        };
        let name = &rest[..end];
        matches!(name, "amp" | "lt" | "gt" | "quot" | "apos" | "nbsp")
            || name
                .strip_prefix("#x")
                .or_else(|| name.strip_prefix("#X"))
                .is_some_and(|hex| !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()))
            || name.strip_prefix('#').is_some_and(|digits| {
                !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
            })
    })
}

/// Whether the HTML tokenizer, which reads `<` as a browser does, finds a
/// line break or the end of an element that formats or structures text.
fn has_markup(text: &str) -> bool {
    struct Markup(Cell<bool>);
    impl TokenSink for Markup {
        type Handle = ();

        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            if let Token::TagToken(tag) = token {
                let found = match tag.kind {
                    TagKind::StartTag => tag.name == local_name!("br"),
                    TagKind::EndTag => matches!(
                        tag.name,
                        local_name!("a")
                            | local_name!("b")
                            | local_name!("big")
                            | local_name!("blockquote")
                            | local_name!("body")
                            | local_name!("center")
                            | local_name!("code")
                            | local_name!("del")
                            | local_name!("div")
                            | local_name!("em")
                            | local_name!("font")
                            | local_name!("h1")
                            | local_name!("h2")
                            | local_name!("h3")
                            | local_name!("h4")
                            | local_name!("h5")
                            | local_name!("h6")
                            | local_name!("html")
                            | local_name!("i")
                            | local_name!("li")
                            | local_name!("ol")
                            | local_name!("p")
                            | local_name!("pre")
                            | local_name!("s")
                            | local_name!("small")
                            | local_name!("span")
                            | local_name!("strike")
                            | local_name!("strong")
                            | local_name!("sub")
                            | local_name!("sup")
                            | local_name!("table")
                            | local_name!("td")
                            | local_name!("tr")
                            | local_name!("u")
                            | local_name!("ul")
                    ),
                };
                if found {
                    self.0.set(true);
                }
            }
            TokenSinkResult::Continue
        }
    }
    let tokenizer = Tokenizer::new(Markup(Cell::new(false)), Default::default());
    let input = BufferQueue::default();
    input.push_back(text.into());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.0.get()
}

fn render(mut html: &str, description: bool, limit: usize, omit_legacy: bool) -> String {
    let tokenizer = Tokenizer::new(
        Sink(RefCell::new(Text {
            out: String::with_capacity(html.len().min(1 << 16)),
            description,
            omit_legacy,
            ..Text::default()
        })),
        Default::default(),
    );
    let input = BufferQueue::default();
    // Feed a preview in chunks so a large body needn't be copied in full.
    let chunk = if limit == usize::MAX {
        html.len()
    } else {
        16 * 1024
    };
    while !html.is_empty() && tokenizer.sink.0.borrow().out.len() <= limit {
        let (part, rest) = html.split_at(html.floor_char_boundary(chunk));
        input.push_back(part.into());
        let _ = tokenizer.feed(&input);
        html = rest;
    }
    tokenizer.end();
    let mut text = tokenizer.sink.0.into_inner();
    text.end_link();
    text.out
}

/// Whether a reader never sees what the element holds, and how the
/// tokenizer reads that: as text for some, which is what they hold.
fn hidden(name: &LocalName) -> Option<Option<RawKind>> {
    Some(match *name {
        local_name!("head") | local_name!("template") => None,
        local_name!("title") => Some(RawKind::Rcdata),
        local_name!("script") => Some(RawKind::ScriptData),
        local_name!("style")
        | local_name!("iframe")
        | local_name!("noembed")
        | local_name!("noframes") => Some(RawKind::Rawtext),
        _ => return None,
    })
}

/// Elements a browser shows as blocks, from the rendering section of the
/// HTML standard: flow content, lists and tables.
fn is_block(name: &LocalName) -> bool {
    matches!(
        *name,
        local_name!("address")
            | local_name!("article")
            | local_name!("aside")
            | local_name!("blockquote")
            | local_name!("caption")
            | local_name!("center")
            | local_name!("dd")
            | local_name!("details")
            | local_name!("dialog")
            | local_name!("dir")
            | local_name!("div")
            | local_name!("dl")
            | local_name!("dt")
            | local_name!("fieldset")
            | local_name!("figcaption")
            | local_name!("figure")
            | local_name!("footer")
            | local_name!("form")
            | local_name!("h1")
            | local_name!("h2")
            | local_name!("h3")
            | local_name!("h4")
            | local_name!("h5")
            | local_name!("h6")
            | local_name!("header")
            | local_name!("hgroup")
            | local_name!("hr")
            | local_name!("legend")
            | local_name!("li")
            | local_name!("listing")
            | local_name!("main")
            | local_name!("menu")
            | local_name!("nav")
            | local_name!("ol")
            | local_name!("p")
            | local_name!("plaintext")
            | local_name!("pre")
            | local_name!("search")
            | local_name!("section")
            | local_name!("summary")
            | local_name!("table")
            | local_name!("tbody")
            | local_name!("tfoot")
            | local_name!("thead")
            | local_name!("tr")
            | local_name!("ul")
            | local_name!("xmp")
    )
}

/// Elements whose white space shows as written.
fn keeps_space(name: &LocalName) -> bool {
    matches!(
        *name,
        local_name!("pre")
            | local_name!("listing")
            | local_name!("plaintext")
            | local_name!("textarea")
            | local_name!("xmp")
    )
}

/// What a head may hold. Anything else starts the body, as the HTML parser
/// closes the head before it.
fn in_head(name: &LocalName) -> bool {
    matches!(
        *name,
        local_name!("base")
            | local_name!("basefont")
            | local_name!("bgsound")
            | local_name!("head")
            | local_name!("html")
            | local_name!("link")
            | local_name!("meta")
            | local_name!("noframes")
            | local_name!("noscript")
            | local_name!("script")
            | local_name!("style")
            | local_name!("template")
            | local_name!("title")
    )
}

/// The roots of SVG and MathML, whose elements HTML takes in.
fn is_foreign(name: &LocalName) -> bool {
    matches!(*name, local_name!("svg") | local_name!("math"))
}

/// HTML's white space, which runs of collapse to one space. Other spaces,
/// such as the no-break space, are text.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{c}' | '\r')
}

#[derive(Default)]
struct Text {
    out: String,
    /// The hidden elements that are open, innermost last.
    hidden: Vec<LocalName>,
    /// Whether the head is behind, so a `<head>` is ignored as the parser
    /// ignores it.
    past_head: bool,
    /// How many open elements keep their white space.
    preformatted: usize,
    /// How many SVG and MathML elements are open. Only in them can an
    /// element be written as empty, and the parser reads their style sheets
    /// and scripts as markup.
    foreign: usize,
    /// Whether the last token started `<pre>`, whose first line break HTML
    /// leaves out.
    after_pre: bool,
    /// Whether the line being written has text.
    in_line: bool,
    /// Whether white space came after the line's last text.
    space: bool,
    description: bool,
    /// RFC 9788 §4.5.3.3, only in explicitly marked encrypted parts.
    omit_legacy: bool,
    legacy_divs: usize,
    lists: Vec<Option<u32>>,
    marker: Option<String>,
    link: Option<(usize, String)>,
    link_closed: bool,
}

impl Text {
    fn in_head_only(&self) -> bool {
        matches!(self.hidden.as_slice(), [open] if *open == local_name!("head"))
    }

    /// Leaves the head, as the parser does before what a head can't hold.
    fn start_body(&mut self) {
        if self.in_head_only() {
            self.hidden.clear();
        }
        self.past_head = true;
    }

    fn text(&mut self, mut text: &str, after_pre: bool) {
        if self.in_head_only() {
            match text.find(|c: char| !is_space(c)) {
                Some(start) => {
                    self.start_body();
                    text = &text[start..];
                }
                None => return,
            }
        }
        if self.legacy_divs != 0 || !self.hidden.is_empty() {
            return;
        }
        self.past_head = true;
        if self.preformatted > 0 {
            if after_pre {
                text = text.strip_prefix('\n').unwrap_or(text);
            }
            for line in text.split_inclusive('\n') {
                let (words, ends) = match line.strip_suffix('\n') {
                    Some(words) => (words, true),
                    None => (line, false),
                };
                if !words.is_empty() {
                    self.word(words);
                }
                if ends {
                    self.break_line();
                }
            }
            return;
        }
        // White space separates the pieces, however much of it there is.
        for (index, word) in text.split(is_space).enumerate() {
            self.space |= index > 0;
            if !word.is_empty() {
                self.word(word);
            }
        }
    }

    fn word(&mut self, word: &str) {
        if let Some(marker) = self.marker.take() {
            self.out.push_str(&marker);
            self.in_line = true;
        }
        if std::mem::take(&mut self.space) && self.in_line {
            self.out.push(' ');
        }
        self.out.push_str(word);
        self.in_line = true;
    }

    /// Ends the line being written, if it has text.
    fn end_line(&mut self) {
        if self.in_line {
            self.break_line();
        }
        self.space = false;
    }

    fn break_line(&mut self) {
        self.out.push('\n');
        self.in_line = false;
        self.space = false;
    }

    fn start_tag(&mut self, tag: &Tag) -> TokenSinkResult<()> {
        let name = &tag.name;
        if !in_head(name) {
            self.start_body();
        }
        // In HTML only void elements are empty, so `<style/>` holds what
        // follows it, as a browser reads it.
        let empty = tag.self_closing && self.foreign > 0;
        let html = self.foreign == 0;
        if is_foreign(name) && !tag.self_closing {
            self.foreign += 1;
        }
        if self.omit_legacy
            && *name == local_name!("div")
            && !empty
            && (self.legacy_divs > 0
                || tag.attrs.iter().any(|a| {
                    a.name.local == local_name!("class")
                        && a.value
                            .split_ascii_whitespace()
                            .any(|c| c == "header-protection-legacy-display")
                }))
        {
            self.legacy_divs += 1;
            return TokenSinkResult::Continue;
        }
        if let Some(raw) = hidden(name) {
            if (*name == local_name!("head") && self.past_head) || empty {
                return TokenSinkResult::Continue;
            }
            self.hidden.push(name.clone());
            return match raw {
                Some(raw) if html => TokenSinkResult::RawData(raw),
                _ => TokenSinkResult::Continue,
            };
        }
        if self.legacy_divs != 0 || !self.hidden.is_empty() {
            return TokenSinkResult::Continue;
        }
        match *name {
            local_name!("br") => self.break_line(),
            local_name!("td") | local_name!("th") => self.space = true,
            _ if is_block(name) => self.end_line(),
            _ => {}
        }
        if self.description {
            match *name {
                local_name!("ul") => self.lists.push(None),
                local_name!("ol") => self.lists.push(Some(
                    tag.attrs
                        .iter()
                        .find(|a| a.name.local == local_name!("start"))
                        .and_then(|a| a.value.parse().ok())
                        .unwrap_or(1),
                )),
                local_name!("li") => {
                    self.marker = Some(match self.lists.last_mut() {
                        Some(Some(number)) => {
                            let marker = format!("{number}. ");
                            *number = number.saturating_add(1);
                            marker
                        }
                        _ => "• ".into(),
                    });
                }
                local_name!("a") => {
                    let href = tag
                        .attrs
                        .iter()
                        .find(|a| a.name.local == local_name!("href"))
                        .map(|a| a.value.trim())
                        .filter(|url| {
                            // Match the link schemes the rich editor can keep.
                            ["http://", "https://", "mailto:"].iter().any(|scheme| {
                                url.get(..scheme.len())
                                    .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
                            })
                        });
                    if self.link.as_ref().map(|(_, url)| url.as_str()) != href {
                        self.end_link();
                        self.link = href.map(|url| {
                            (
                                self.out.len() + self.marker.as_ref().map_or(0, String::len),
                                url.to_owned(),
                            )
                        });
                    }
                }
                _ => {}
            }
        }
        if empty || !keeps_space(name) {
            return TokenSinkResult::Continue;
        }
        self.preformatted += 1;
        self.after_pre = *name != local_name!("xmp") && *name != local_name!("plaintext");
        match *name {
            local_name!("textarea") if html => TokenSinkResult::RawData(RawKind::Rcdata),
            local_name!("xmp") if html => TokenSinkResult::RawData(RawKind::Rawtext),
            local_name!("plaintext") if html => TokenSinkResult::Plaintext,
            _ => TokenSinkResult::Continue,
        }
    }

    fn end_tag(&mut self, tag: &Tag) {
        let name = &tag.name;
        if is_foreign(name) {
            self.foreign = self.foreign.saturating_sub(1);
        }
        if self.legacy_divs != 0 && *name == local_name!("div") {
            self.legacy_divs -= 1;
            return;
        }
        if let Some(open) = self.hidden.iter().rposition(|hidden| hidden == name) {
            self.hidden.truncate(open);
            self.past_head |= *name == local_name!("head");
            return;
        }
        // The parser closes the head before these, and reads `</br>` as
        // `<br>`.
        if matches!(
            *name,
            local_name!("body") | local_name!("html") | local_name!("br")
        ) {
            self.start_body();
        }
        if self.legacy_divs != 0 || !self.hidden.is_empty() {
            return;
        }
        if self.description {
            match *name {
                local_name!("a") => self.link_closed = true,
                local_name!("ul") | local_name!("ol") => {
                    self.lists.pop();
                }
                local_name!("li") => self.marker = None,
                _ => {}
            }
        }
        match *name {
            local_name!("br") => self.break_line(),
            local_name!("td") | local_name!("th") => self.space = true,
            _ if is_block(name) => self.end_line(),
            _ => {}
        }
        if keeps_space(name) {
            self.preformatted = self.preformatted.saturating_sub(1);
        }
    }

    fn end_link(&mut self) {
        if let Some((start, url)) = self.link.take() {
            let label = self.out.get(start..).unwrap_or_default().trim();
            if label != url && label != url.strip_prefix("mailto:").unwrap_or(&url) {
                let trailing = std::mem::replace(&mut self.space, true);
                self.word(&format!("<{url}>"));
                self.space = trailing;
            }
        }
    }
}

struct Sink(RefCell<Text>);

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut text = self.0.borrow_mut();
        // The composer emits adjacent anchors for differently styled runs
        // of a single link. Wait one token before writing its address.
        if std::mem::take(&mut text.link_closed)
            && !matches!(&token, Token::TagToken(tag) if tag.kind == TagKind::StartTag && tag.name == local_name!("a"))
        {
            text.end_link();
        }
        let after_pre = std::mem::take(&mut text.after_pre);
        match token {
            Token::CharacterTokens(characters) => text.text(&characters, after_pre),
            Token::TagToken(tag) if tag.kind == TagKind::StartTag => return text.start_tag(&tag),
            Token::TagToken(tag) => text.end_tag(&tag),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::{description_is_html, has_reference, html_to_text};

    #[test]
    fn a_reference_is_looked_for_only_just_after_its_ampersand() {
        // A long run with no `;` is read once, not once for each `&`.
        assert!(!has_reference(&"&".repeat(1 << 20)));
        assert!(has_reference(&format!("{}&amp;", "&".repeat(1 << 20))));
        assert!(!has_reference("&amp is not one; nor &verylongname;"));
    }

    #[test]
    fn a_description_is_html_only_when_it_clearly_is() {
        for html in [
            "<ul><li>One</li></ul>",
            "Line<br>next",
            "Read the <a href=\"https://example.com/doc\">doc</a>",
            "<b>Agenda</b>",
            "Deploy &amp; verify",
            "11:30&#8211;12:00",
            "a&nbsp;b",
        ] {
            assert!(description_is_html(html), "{html}");
        }
        for text in [
            "a < b and c > d",
            "Ask Ana <ana@example.com>",
            "Use <b> for bold",
            "R&D; AT&T",
            "Fish & chips",
            "x <3 y",
            "",
        ] {
            assert!(!description_is_html(text), "{text}");
        }
    }

    #[test]
    fn what_a_reader_never_sees_is_left_out() {
        let html = "<html><head lang=\"en\"><title>Weekly</title><style>.c{padding:0}</style></head>\
            <body>x<style type=\"text/css\">.a{color:red}</style>y\
            <script>if (a<b) { x = '</p>'; }</script><template><p>tpl</p></template>\
            <!--[if mso]><p>Outlook only</p><![endif]--></body></html>";
        assert_eq!(html_to_text(html), "xy");
        // Only void elements are empty in HTML, so this style sheet holds the
        // rest, as the reader's parser and a browser read it.
        assert_eq!(
            html_to_text("<p>Shown</p><style/><p>Not shown</p>"),
            "Shown\n"
        );
        // An SVG element can be empty, and its title and style sheet aren't
        // drawn.
        assert_eq!(
            html_to_text(
                "<svg><title>Logo icon</title><style>.a{fill:red}</style><title/>\
                 <text>Logo</text></svg><p>Shown</p>"
            ),
            "Logo\nShown\n"
        );
    }

    #[test]
    fn blocks_end_their_lines() {
        assert_eq!(
            html_to_text(
                "<div>One</div><div>Two</div><span>three</span> <b>four</b>\
                 <ul><li>First</li><li>Second</li></ul>Tail<br>after<br><br>end"
            ),
            "One\nTwo\nthree four\nFirst\nSecond\nTail\nafter\n\nend"
        );
        // A table's rows end lines, and its cells are kept apart.
        assert_eq!(
            html_to_text(
                "<table><tr><td>Price</td><td>$5</td></tr>\
                 <tr><td><table><tr><td>a</td><td>b</td></tr></table></td><td>c</td></tr></table>"
            ),
            "Price $5\na b\nc\n"
        );
    }

    #[test]
    fn white_space_collapses_outside_preformatted_text() {
        assert_eq!(
            html_to_text("<p>  Fish \n\t&amp;  chips </p><pre>\nline one\n  indented</pre>after"),
            "Fish & chips\nline one\n  indented\nafter"
        );
        // A no-break space is text, as a browser keeps it.
        assert_eq!(html_to_text("a&nbsp;&nbsp;b"), "a\u{a0}\u{a0}b");
    }

    #[test]
    fn markup_reads_as_a_browser_reads_it() {
        assert_eq!(
            html_to_text("Tom &amp; Jerry&#39;s &quot;show&quot; &lt;3 &euro;5 &amp"),
            "Tom & Jerry's \"show\" <3 €5 &"
        );
        assert_eq!(html_to_text("<img alt=\"a > b\">text"), "text");
    }

    #[test]
    fn a_head_ends_where_the_body_begins() {
        // The end of the head is optional, and text can't be in one.
        assert_eq!(
            html_to_text("<html><head><meta charset=utf-8><title>T</title><body><p>Body</p>"),
            "Body\n"
        );
        assert_eq!(
            html_to_text("<head><title>T</title>Hello <b>there</b></head><p>after</p>"),
            "Hello there\nafter\n"
        );
        // Once the body has begun, a head is ignored.
        assert_eq!(
            html_to_text("<p>body</p><head><title>T</title></head><p>more</p>"),
            "body\nmore\n"
        );
    }
}
