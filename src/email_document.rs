//! Non-rendering email policies. Tokenization bounds work before recursive layout.
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use std::{borrow::Cow, cell::RefCell, sync::Arc};

// The path is from this folder where the renderer probe takes in this file too.
#[path = "email_document/pictures.rs"]
pub(crate) mod pictures;
pub(crate) use pictures::{EmbeddedPictures, PictureFiles};

pub const MAX_HTML_BYTES: usize = 24 * 1024 * 1024;
const MAX_TAGS: usize = 20_000;
pub(crate) const MAX_DEPTH: usize = 96;
const MAX_TEXT_BYTES: usize = 1_000_000;
const MAX_CSS_BYTES: usize = 512 * 1024;

pub fn escape(text: &str) -> String {
    let extra: usize = text
        .bytes()
        .map(|byte| match byte {
            b'&' => 4,
            b'<' | b'>' => 3,
            b'"' => 5,
            _ => 0,
        })
        .sum();
    let mut output = String::with_capacity(text.len() + extra);
    append_escaped(&mut output, text);
    output
}

pub(crate) fn append_escaped(output: &mut String, text: &str) {
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        let escaped = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            _ => continue,
        };
        output.push_str(&text[start..index]);
        output.push_str(escaped);
        start = index + 1;
    }
    output.push_str(&text[start..]);
}

#[derive(Default)]
struct Scan {
    stack: Vec<html5ever::LocalName>,
    count: usize,
    excessive: bool,
    text: String,
    remote: bool,
    export: String,
    raw: Option<html5ever::LocalName>,
    /// The text of the open `<style>`. The tokenizer hands it over a line at
    /// a time, and a URL or a block can span lines.
    style: String,
    emit_export: bool,
    /// For a printed message, the pictures its reader shows, by their addresses.
    pictures: Option<Pictures>,
    /// The attributes of a printed message's `<html>` and `<body>`.
    printed_html: Option<String>,
    printed_body: Option<String>,
    /// Those of its `<body>` that color the whole page.
    printed_colors: String,
    collect_text: bool,
    truncated: bool,
    /// The long addresses that the page being read has short ones for.
    shortened: Option<Arc<EmbeddedPictures>>,
    /// Whether one of those is where it isn't read as a picture's address.
    misplaced: bool,
}
impl Scan {
    /// How many bytes longer `text` is in the message itself.
    fn left_out(&self, text: &str) -> usize {
        self.shortened
            .as_ref()
            .map_or(0, |pictures| pictures.left_out(text))
    }
    fn excessive_css(&self, css: &str) -> bool {
        css.len() + self.left_out(css) > MAX_CSS_BYTES || excessive_css(css)
    }
    fn end_style(&mut self) {
        if self.style.is_empty() {
            return;
        }
        let style = std::mem::take(&mut self.style);
        self.remote |= css_remote(&style);
        self.excessive |= self.excessive_css(&style);
        if self.pictures.is_some() {
            self.export.push_str(&printed_sheet(&style));
        }
    }
    fn append_text(&mut self, text: &str) {
        if !self.collect_text {
            return;
        }
        let remaining = MAX_TEXT_BYTES.saturating_sub(self.text.len());
        let end = text.floor_char_boundary(remaining.min(text.len()));
        self.text.push_str(&text[..end]);
        if end < text.len() {
            self.truncated = true;
            self.excessive = true;
        }
    }
}
fn void_element(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// A picture that a reader shows from the web, to print with its message.
pub(crate) struct Picture {
    /// The picture itself, as a `data:` address.
    pub(crate) data: String,
    /// How wide it is when the message doesn't say. The reader may keep it smaller.
    pub(crate) width: u32,
}
/// By the addresses that the message has for them.
pub(crate) type Pictures = std::collections::HashMap<String, Picture>;

/// An `<img>` as a printed message has it: with the picture its reader shows, at once, and
/// without the other sizes a browser would choose from.
fn export_picture(output: &mut String, attributes: &[html5ever::Attribute], pictures: &Pictures) {
    let attribute = |name: &str| {
        attributes
            .iter()
            .find(|attribute| attribute.name.local.as_str() == name)
    };
    let shown = attribute("src").and_then(|source| pictures.get(source.value.as_ref()));
    output.push_str("<img");
    for attribute in attributes {
        let name = attribute.name.local.as_str();
        if name.starts_with("on") || matches!(name, "srcset" | "sizes" | "loading") {
            continue;
        }
        let value = match shown {
            Some(picture) if name == "src" => &picture.data,
            _ => attribute.value.as_ref(),
        };
        output.push(' ');
        output.push_str(name);
        output.push_str("=\"");
        append_escaped(output, value);
        output.push('"');
    }
    if let Some(picture) = shown
        && attribute("width").is_none()
        && attribute("height").is_none()
    {
        output.push_str(&format!(" width=\"{}\"", picture.width));
    }
    output.push('>');
}

/// The attributes that `kept` names, but none that runs a script.
fn export_attributes(
    output: &mut String,
    attributes: &[html5ever::Attribute],
    kept: impl Fn(&str) -> bool,
) {
    for attribute in attributes {
        let name = attribute.name.local.as_str();
        if !name.starts_with("on") && name != "srcdoc" && kept(name) {
            output.push(' ');
            output.push_str(name);
            output.push_str("=\"");
            append_escaped(output, &attribute.value);
            output.push('"');
        }
    }
}

/// The elements that a page has once. A printed page has its own.
fn page_element(name: &str) -> bool {
    matches!(name, "html" | "head" | "body")
}

struct Sink(RefCell<Scan>);
impl TokenSink for Sink {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut s = self.0.borrow_mut();
        match token {
            Token::TagToken(tag) => {
                let name = tag.name;
                if tag.kind == TagKind::EndTag {
                    if let Some(index) = s.stack.iter().rposition(|n| n == &name) {
                        s.stack.truncate(index);
                    }
                    if matches!(name.as_str(), "script" | "style" | "title") {
                        s.end_style();
                        s.raw = None;
                    }
                    let page = s.pictures.is_some() && page_element(name.as_str());
                    if s.emit_export
                        && !page
                        && !matches!(name.as_str(), "meta" | "base" | "link" | "script")
                    {
                        s.export.push_str("</");
                        s.export.push_str(&name);
                        s.export.push('>');
                    }
                    if matches!(
                        name.as_str(),
                        "p" | "div" | "tr" | "li" | "pre" | "h1" | "h2" | "h3"
                    ) {
                        s.append_text("\n");
                    }
                } else {
                    s.count += 1;
                    if !void_element(name.as_str()) {
                        if s.stack.len() <= MAX_DEPTH {
                            s.stack.push(name.clone());
                        } else {
                            s.excessive = true;
                        }
                    }
                    if s.count > MAX_TAGS || s.stack.len() > MAX_DEPTH {
                        s.excessive = true;
                    }
                    // Their content is text, whatever it looks like.
                    s.misplaced |= s.shortened.is_some()
                        && matches!(name.as_str(), "textarea" | "xmp" | "plaintext");
                    for attr in &tag.attrs {
                        let value = attr.value.as_ref();
                        let attr_name = attr.name.local.as_str();
                        if !matches!(attr_name, "src" | "background" | "style")
                            && s.left_out(value) > 0
                        {
                            s.misplaced = true;
                        }
                        if (matches!(attr_name, "colspan" | "rowspan" | "span")
                            && value.parse::<u64>().is_ok_and(|n| n > 512))
                            || (attr_name == "style" && s.excessive_css(value))
                        {
                            s.excessive = true;
                        }
                        if (name.as_str() == "img"
                            && attr.name.local.as_str() == "src"
                            && is_remote(value))
                            || (attr.name.local.as_str() == "style" && css_remote(value))
                        {
                            s.remote = true;
                        }
                    }
                    let s = &mut *s;
                    if let Some(pictures) = &s.pictures
                        && matches!(name.as_str(), "img" | "source")
                    {
                        // A `<source>` only offers the picture beside it in other sizes.
                        if name.as_str() == "img" {
                            export_picture(&mut s.export, &tag.attrs, pictures);
                        }
                    } else if s.pictures.is_some() && page_element(name.as_str()) {
                        let mut attributes = String::new();
                        export_attributes(&mut attributes, &tag.attrs, |_| true);
                        match name.as_str() {
                            "html" => {
                                s.printed_html.get_or_insert(attributes);
                            }
                            "body" if s.printed_body.is_none() => {
                                s.printed_body = Some(attributes);
                                export_attributes(&mut s.printed_colors, &tag.attrs, |name| {
                                    matches!(name, "bgcolor" | "text" | "background")
                                });
                            }
                            _ => {}
                        }
                    } else if s.emit_export
                        && !matches!(name.as_str(), "meta" | "base" | "link" | "script")
                    {
                        s.export.push('<');
                        s.export.push_str(&name);
                        export_attributes(&mut s.export, &tag.attrs, |_| true);
                        s.export.push('>');
                    }
                    if name.as_str() == "br" {
                        s.append_text("\n");
                    }
                    if name.as_str() == "img"
                        && let Some(alt) = tag.attrs.iter().find(|a| a.name.local.as_str() == "alt")
                    {
                        s.append_text(&alt.value);
                    }
                    if matches!(name.as_str(), "script" | "style" | "title") {
                        s.raw = Some(name.clone());
                        return TokenSinkResult::RawData(if name.as_str() == "title" {
                            html5ever::tokenizer::states::RawKind::Rcdata
                        } else {
                            html5ever::tokenizer::states::RawKind::Rawtext
                        });
                    }
                }
            }
            Token::CharacterTokens(text) => {
                if s.raw.as_deref() == Some("style") {
                    s.style.push_str(&text);
                    // A printed message's sheet waits for its end (`end_style`).
                    if s.emit_export && s.pictures.is_none() {
                        s.export.push_str(&text);
                    }
                } else if s.raw.as_deref() != Some("script") {
                    if s.left_out(&text) > 0 {
                        s.misplaced = true;
                    }
                    if s.emit_export {
                        append_escaped(&mut s.export, &text);
                    }
                    if s.raw.is_none() {
                        s.append_text(&text);
                    }
                }
            }
            // A sheet left open runs to the end of the message.
            Token::EOFToken => s.end_style(),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}
fn scan(html: &str, emit_export: bool, collect_text: bool) -> Scan {
    let scan = Scan {
        emit_export,
        collect_text,
        ..Default::default()
    };
    scan_into(html, scan)
}

fn scan_into(html: &str, scan: Scan) -> Scan {
    let sink = Sink(RefCell::new(scan));
    let tokenizer = Tokenizer::new(sink, Default::default());
    let input = BufferQueue::default();
    input.push_back(html.into());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.0.into_inner()
}
/// A message's style sheet as its printed page has it (`export`). Selectors for `html`, `body`
/// and `:root` name the elements that stand for them there. Each `@page`, however deep, becomes a
/// rule that browsers don't know and leave out up to the same place (CSS Syntax 3, section
/// 5.5.2), since the person who prints chooses the paper. All else stays as it is, also in a
/// broken sheet.
fn printed_sheet(css: &str) -> String {
    use cssparser::Token as CssToken;

    /// What a list of tokens is.
    #[derive(Clone, Copy, PartialEq)]
    enum List {
        Rules,
        Selector,
        Other,
    }
    type Changes = Vec<(std::ops::Range<usize>, &'static str)>;

    fn collect(parser: &mut cssparser::Parser<'_>, list: List, changes: &mut Changes) {
        // Of the rule that is being read, if it starts with an `@`: whether it holds rules.
        let mut at_rule = None;
        // Whether that is `@scope`, which has selectors in parentheses.
        let mut scope = false;
        // The `:` or `.` right before, and where it is.
        let mut before = None;
        loop {
            let start = parser.position().byte_index();
            let Ok(token) = parser.next_including_whitespace_and_comments() else {
                return;
            };
            let selector = list == List::Selector || (list == List::Rules && at_rule.is_none());
            let mut mark = None;
            let mut change = None;
            let mut block = None;
            match token {
                CssToken::Colon => mark = Some((':', start)),
                CssToken::Delim('.') => mark = Some(('.', start)),
                CssToken::AtKeyword(name) => {
                    if name.eq_ignore_ascii_case("page") {
                        change = Some((start, "@not-printed"));
                    }
                    let holds_rules = ["media", "supports", "layer", "container", "scope"];
                    let holds_rules = holds_rules.iter().any(|at| name.eq_ignore_ascii_case(at));
                    at_rule = Some(holds_rules);
                    scope = name.eq_ignore_ascii_case("scope");
                }
                CssToken::Ident(name) if selector => {
                    let is = |other| name.eq_ignore_ascii_case(other);
                    change = match before {
                        None if is("html") => Some((start, "printed-html")),
                        None if is("body") => Some((start, "printed-body")),
                        Some((':', colon)) if is("root") => Some((colon, "[printed-root]")),
                        _ => None,
                    };
                }
                CssToken::Semicolon => at_rule = None,
                CssToken::CurlyBracketBlock => {
                    let rules = list == List::Rules && at_rule.take() == Some(true);
                    block = Some(if rules { List::Rules } else { List::Other });
                }
                CssToken::Function(_) | CssToken::ParenthesisBlock => {
                    block = Some(if selector || scope {
                        List::Selector
                    } else {
                        List::Other
                    });
                }
                CssToken::SquareBracketBlock => block = Some(List::Other),
                _ => {}
            }
            before = mark;
            if let Some((start, name)) = change {
                changes.push((start..parser.position().byte_index(), name));
            }
            if let Some(list) = block {
                // The parser refuses blocks more than 75 deep. The loop then reads on inside
                // them, so that no `@page` is missed.
                let _: Result<(), cssparser::ParseError<()>> = parser.parse_nested_block(|block| {
                    collect(block, list, changes);
                    Ok(())
                });
            }
        }
    }

    let mut changes = Changes::new();
    collect(&mut cssparser::Parser::new(css), List::Rules, &mut changes);
    let mut output = String::with_capacity(css.len());
    let mut from = 0;
    for (place, name) in changes {
        output.push_str(&css[from..place.start]);
        output.push_str(name);
        from = place.end;
    }
    output.push_str(&css[from..]);
    output
}

fn excessive_css(css: &str) -> bool {
    if css.len() > MAX_CSS_BYTES {
        return true;
    }
    css_tokens_excessive(&mut cssparser::Parser::new(css), 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CssDeclState {
    Start,
    AfterMsoName,
    MsoValue,
    Other,
}

// Outlook stores 32-bit integer identifiers in mso-* metadata such as
// mso-list-id, mso-list-template-ids, and mso-font-signature. Standard CSS
// layout engines ignore mso-* properties, so their finite unitless numbers
// cannot enlarge layout.
fn is_mso_property(name: &str) -> bool {
    name.len() > 4 && name.as_bytes()[..4].eq_ignore_ascii_case(b"mso-")
}

fn css_tokens_excessive(parser: &mut cssparser::Parser<'_>, depth: usize) -> bool {
    use cssparser::Token as CssToken;
    if depth > 64 {
        return true;
    }
    let mut state = CssDeclState::Start;
    while let Ok(token) = parser.next() {
        let mut next_state = match state {
            CssDeclState::MsoValue => CssDeclState::MsoValue,
            CssDeclState::Start | CssDeclState::AfterMsoName | CssDeclState::Other => {
                CssDeclState::Other
            }
        };
        match token {
            CssToken::Semicolon => next_state = CssDeclState::Start,
            CssToken::Ident(name) if state == CssDeclState::Start => {
                next_state = if is_mso_property(name) {
                    CssDeclState::AfterMsoName
                } else {
                    CssDeclState::Other
                };
            }
            CssToken::Colon if state == CssDeclState::AfterMsoName => {
                next_state = CssDeclState::MsoValue;
            }
            // Bound numeric magnitude, not decimal precision or digits in URLs,
            // selectors, comments, strings, colors, and mso-* identifiers.
            // Marketing generators routinely emit widths like 172.89473684210526px.
            CssToken::Number { value, .. }
                if !value.is_finite()
                    || (state != CssDeclState::MsoValue && value.abs() >= 100_000_000.0) =>
            {
                return true;
            }
            CssToken::Dimension { value, .. }
                if !value.is_finite() || value.abs() >= 100_000_000.0 =>
            {
                return true;
            }
            CssToken::Percentage { unit_value, .. }
                if !unit_value.is_finite() || unit_value.abs() >= 1_000_000.0 =>
            {
                return true;
            }
            CssToken::Function(name) if name.eq_ignore_ascii_case("url") => {
                // Contents are resource identifiers, not layout expressions.
            }
            CssToken::Function(name) => {
                let repeat = name.eq_ignore_ascii_case("repeat");
                let mut excessive = false;
                let _: Result<(), cssparser::ParseError<()>> =
                    parser.parse_nested_block(|nested| {
                        if repeat
                            && nested
                                .try_parse(|p| p.expect_number())
                                .is_ok_and(|n| n > 512.0)
                        {
                            excessive = true;
                        }
                        excessive |= css_tokens_excessive(nested, depth + 1);
                        Ok(())
                    });
                if excessive {
                    return true;
                }
            }
            CssToken::ParenthesisBlock
            | CssToken::CurlyBracketBlock
            | CssToken::SquareBracketBlock => {
                if matches!(token, CssToken::CurlyBracketBlock) {
                    next_state = CssDeclState::Start;
                }
                let mut excessive = false;
                let _: Result<(), cssparser::ParseError<()>> =
                    parser.parse_nested_block(|nested| {
                        excessive = css_tokens_excessive(nested, depth + 1);
                        Ok(())
                    });
                if excessive {
                    return true;
                }
            }
            _ => {}
        }
        state = next_state;
    }
    false
}

// HTML templates contain indentation and empty spacer rows. Preserve paragraph
// separation and preformatted indentation without making recovery text start
// thousands of blank lines below the viewport.
fn readable_fallback(text: &str) -> String {
    let mut result = String::new();
    let mut blank = false;
    for line in text.trim().lines() {
        if line.trim().is_empty() {
            if !blank {
                result.push('\n');
            }
            blank = true;
        } else {
            result.push_str(line.trim_end());
            result.push('\n');
            blank = false;
        }
    }
    result.truncate(result.trim_end().len());
    result
}

/// Whether `value` is a web address, read the way URL parsers read it: they
/// skip spaces and control characters before it and drop tabs and line
/// breaks anywhere in it.
pub(crate) fn is_remote(value: &str) -> bool {
    let start: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .skip_while(|c| *c <= ' ')
        .take(6)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    start.starts_with("https:") || start.starts_with("http:") || start.starts_with("//")
}

/// Whether CSS names something on the web: in `url()`, or as a string such
/// as `@import "https://…"` or `image-set()` takes. The tokens are read as
/// a CSS parser reads them, escapes resolved. Any string that reads as a
/// web address counts, since this only decides whether to offer loading
/// remote content.
pub(crate) fn css_remote(css: &str) -> bool {
    css_tokens_remote(&mut cssparser::Parser::new(css), 0)
}

fn css_tokens_remote(parser: &mut cssparser::Parser<'_>, depth: usize) -> bool {
    use cssparser::Token as CssToken;
    if depth > 64 {
        return true;
    }
    while let Ok(token) = parser.next() {
        match token {
            CssToken::UnquotedUrl(value)
            | CssToken::BadUrl(value)
            | CssToken::QuotedString(value)
                if is_remote(value) =>
            {
                return true;
            }
            CssToken::Function(_)
            | CssToken::ParenthesisBlock
            | CssToken::CurlyBracketBlock
            | CssToken::SquareBracketBlock => {
                let mut remote = false;
                let _: Result<(), cssparser::ParseError<()>> =
                    parser.parse_nested_block(|nested| {
                        remote = css_tokens_remote(nested, depth + 1);
                        Ok(())
                    });
                if remote {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn contains_ascii_case_insensitive(value: &str, needle: &[u8]) -> bool {
    value
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}
/// A message's HTML, read once for all that has to be known about it before
/// it is laid out.
pub struct ScannedHtml {
    html: Arc<str>,
    /// How long it is with the pictures in it that are in files.
    len: usize,
    /// It with short addresses for its pictures, if it has long ones.
    short: Option<String>,
    scan: Scan,
}

impl ScannedHtml {
    pub fn new(html: &str) -> Self {
        Self::of(html.into())
    }

    /// Reads a page that stays in memory for its pictures.
    pub fn of(html: Arc<str>) -> Self {
        let len = html.len();
        Self::with_files(html, len, PictureFiles::default())
    }

    /// The same of one that has short addresses for the pictures in `files`, and
    /// is `len` bytes long with them in it.
    pub(crate) fn with_files(html: Arc<str>, len: usize, files: PictureFiles) -> Self {
        if let Some(shortened) = Self::shortened(&html, len, ["", ""], &files) {
            return shortened;
        }
        let read = &html[..html.floor_char_boundary(html.len().min(MAX_HTML_BYTES))];
        let scan = Scan {
            collect_text: true,
            shortened: EmbeddedPictures::in_files(&html, files).map(Arc::new),
            ..Default::default()
        };
        let scan = scan_into(read, scan);
        Self {
            html,
            len,
            short: None,
            scan,
        }
    }

    /// Reads the page that `html` makes between `before` and `after`. For its
    /// pictures only `html` stays in memory.
    pub fn between(before: &str, html: &Arc<str>, after: &str) -> Self {
        Self::shortened(html, html.len(), [before, after], &PictureFiles::default())
            .unwrap_or_else(|| Self::of(format!("{before}{html}{after}").into()))
    }

    /// `html` between the two parts of `around`, if it has pictures to give
    /// short addresses.
    fn shortened(
        html: &Arc<str>,
        len: usize,
        around: [&str; 2],
        files: &PictureFiles,
    ) -> Option<Self> {
        let [before, after] = around;
        let len = before.len() + len + after.len();
        if len > MAX_HTML_BYTES {
            return None;
        }
        let (short, pictures) = EmbeddedPictures::shorten(html, files)?;
        let short = format!("{before}{short}{after}");
        let scan = Scan {
            collect_text: true,
            shortened: Some(Arc::new(pictures)),
            ..Default::default()
        };
        let scan = scan_into(&short, scan);
        (!scan.misplaced).then(|| Self {
            html: Arc::clone(html),
            len,
            short: Some(short),
            scan,
        })
    }

    /// The pictures that [`Self::bounded`] has short addresses for.
    pub(crate) fn pictures(&self) -> Option<Arc<EmbeddedPictures>> {
        self.scan.shortened.clone().filter(|_| !self.scan.excessive)
    }

    /// Whether it asks for images or styles from the web, for the banner
    /// that offers to load them. What loads is up to the network provider.
    pub fn has_remote_images(&self) -> bool {
        self.scan.remote
    }

    /// Its text, for when it can't be laid out.
    pub fn text(&self) -> String {
        readable_fallback(&self.scan.text)
    }

    /// Its text as a page of its own, for when the rest can't be laid out.
    pub fn as_text(&self) -> String {
        format!(
            "<pre style='margin:16px;font-size:16px;white-space:pre-wrap;overflow-wrap:anywhere;color:#111;background:#fff'>{}</pre>",
            escape(&self.text())
        )
    }

    /// What to lay out, and a notice if that isn't the message as it came.
    pub fn bounded(&self) -> (Cow<'_, str>, Option<String>) {
        if self.len > MAX_HTML_BYTES {
            return ("<p>This message is too large to render. Use the original source or plain text view.</p>".into(), Some("Message exceeds the HTML size limit.".into()));
        }
        if self.scan.excessive {
            return (
                self.as_text().into(),
                Some(if self.scan.truncated { "Message text exceeds the display limit. Full content is available in the original source." } else { "Complex message shown as plain text." }.into()),
            );
        }
        (self.short.as_deref().unwrap_or(&self.html).into(), None)
    }
}

/// The text of `html`.
pub fn fallback(html: &str) -> String {
    ScannedHtml::new(html).text()
}

/// The page a browser opens `html` in.
pub fn export_html(html: &str) -> String {
    export(html, "", None)
}

/// What a printed message has beside its own HTML.
pub(crate) struct PrintedPage<'a> {
    /// What a browser calls the page, and suggests as the name of a PDF.
    pub(crate) title: &'a str,
    /// The HTML above the message.
    pub(crate) head: &'a str,
    pub(crate) pictures: Pictures,
}

/// The message's place on the printed page. What it positions stays in there (CSS Will Change 1,
/// section 3), below the lines above it. Layout containment would do that too, but browsers don't
/// make a page smaller for a wide table in there, which would be cut off. These can't be on the
/// element with the shadow root: `:host` rules in there reach that one, and their important
/// declarations go before the page's (CSS Scoping 1, section 3.3).
const PRINTED_PLACE: &str =
    "display:flow-root;position:relative;z-index:0;will-change:transform;font-size:medium";

/// Before a message's own sheets. The first layer's important rules go before all others: a
/// message with a page of its own, as word processors write them, would leave the lines above it
/// on a sheet by themselves, and one with a fixed height would be cut off. Everything around the
/// message is a block. In an inline element, Chromium leaves the rest of the sheet empty below a
/// picture taller than one, and adds empty sheets.
const PRINTED_SHEET: &str = "<style>@layer{:host,*{page:auto!important}\
     printed-html,printed-body{height:auto!important;min-height:0!important;\
     max-height:none!important;overflow:visible!important}}\
     :host,printed-html,printed-body{display:block}</style>";

/// Prints once everything is here. Browsers from before 2024 leave the template as it is, so this
/// gives the message its shadow root there. `rem` counts from the page's own `<html>`, which takes
/// the size from the message's.
const PRINT: &str = "addEventListener('load',()=>print());\
     const message=document.querySelector('printed-message'),\
     template=message.querySelector('template');\
     if(template){message.attachShadow({mode:'open'}).append(template.content);template.remove()}\
     document.documentElement.style.fontSize=\
     getComputedStyle(message.shadowRoot.querySelector('printed-html')).fontSize";

/// The page `html` prints as, which opens the browser's print dialog.
pub(crate) fn print_html(html: &str, page: PrintedPage<'_>) -> String {
    let title = format!("<title>{}</title>", escape(page.title));
    export(html, &title, Some((page.head, page.pictures)))
}

/// A printed message is in a shadow root, which its style sheets don't reach out of (CSS Scoping
/// 1, section 3). So whatever they hold, the page and the lines above the message keep their look.
fn export(html: &str, title: &str, print: Option<(&str, Pictures)>) -> String {
    // Exports never fetch live remote content. Embedded MIME resources remain
    // available; explicit clicked links still open normally in the browser.
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let (head, pictures) = print.map_or(("", None), |(head, pictures)| (head, Some(pictures)));
    let print = pictures.is_some();
    let policy = if print {
        format!(
            "script-src 'sha256-{}'",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(PRINT.as_bytes()))
        )
    } else {
        "script-src 'none'".into()
    };
    let start = format!(
        "<!doctype html><html><head><meta charset='utf-8'><meta http-equiv='Content-Security-Policy' content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; {policy}; base-uri 'none'; form-action 'none'\">{title}</head>"
    );
    let scan = Scan {
        emit_export: true,
        pictures,
        ..Default::default()
    };
    let scan = scan_into(html, scan);
    let message = scan.export;
    if !print {
        return format!("{start}<body>{message}</body></html>");
    }
    let colors = scan.printed_colors;
    let html = scan.printed_html.unwrap_or_default();
    let body = scan.printed_body.unwrap_or_default();
    format!(
        "{start}<body{colors} style=\"margin:0\">{head}<div style=\"{PRINTED_PLACE}\">\
         <printed-message><template shadowrootmode=\"open\">{PRINTED_SHEET}<printed-html printed-root{html}>\
         <printed-body{body}>{message}</printed-body></printed-html></template></printed-message></div>\
         <script>{PRINT}</script></body></html>"
    )
}

/// The largest message, without its pictures, whose style sheets a quote copies
/// onto its elements. Replies are built as the composer opens, so bigger ones
/// skip that work.
const MAX_INLINED_HTML_BYTES: usize = 2 * 1024 * 1024;

/// One direction per blockquote, in opening order. A quote can start with
/// blank lines or a deeper quote. Only its own first strong text sets the
/// side of its bar. Scan once so deep nesting never re-reads a paragraph.
pub(crate) fn quote_directions<'a>(
    lines: impl Iterator<Item = (usize, &'a str)>,
) -> Vec<unicode_bidi::Direction> {
    use unicode_bidi::{Direction, get_base_direction};

    let mut directions = Vec::new();
    let mut open = Vec::new();
    for (level, content) in lines {
        open.truncate(level);
        while open.len() < level {
            open.push(directions.len());
            directions.push(Direction::Mixed);
        }
        // get_base_direction returns Mixed while there is no strong character.
        if let Some(&index) = open.last()
            && directions[index] == Direction::Mixed
        {
            directions[index] = get_base_direction(content);
        }
    }
    directions
}

/// Which lines of plain text go from right to left. Most follow their own
/// first strong letter. A program that wraps what it sends ends a line where
/// the next word doesn't fit, though, and there the paragraph goes on in the
/// direction it started in, as KMail has it (`looksLikeParaBreak`).
#[derive(Default)]
pub(crate) struct LineDirections {
    /// The quote level and length of the line above, and whether it goes from
    /// right to left, unless it has no letter to tell.
    above: Option<(usize, usize, bool)>,
}

impl LineDirections {
    /// The columns a line is wrapped at, at most (RFC 3676 section 4.2) and
    /// in the programs that wrap the earliest.
    const WRAP: (usize, usize) = (78, 72);

    /// Whether the next line does, which has `content` in a quote of `level`.
    pub(crate) fn next_is_rtl(&mut self, level: usize, content: &str) -> bool {
        use unicode_bidi::{Direction, get_base_direction};

        let columns = |text: &str| text.chars().count();
        let word = content.split_whitespace().next().map_or(0, columns);
        let paragraph = self.above.filter(|&(above, length, _)| {
            above == level && word > 0 && length <= Self::WRAP.0 && length + 1 + word > Self::WRAP.1
        });
        let rtl = match paragraph {
            Some((.., rtl)) => Some(rtl),
            None => match get_base_direction(content) {
                Direction::Ltr => Some(false),
                Direction::Rtl => Some(true),
                Direction::Mixed => None,
            },
        };
        self.above = rtl.map(|rtl| (level, columns(content.trim_end()), rtl));
        rtl == Some(true)
    }
}

/// Ends the quote levels deeper than `level`.
pub(crate) fn close_quotes(html: &mut String, depth: &mut usize, level: usize) {
    while *depth > level {
        html.push_str("</blockquote>");
        *depth -= 1;
    }
}

/// Send physical sides as well as a direction for clients that only
/// understand the older CSS margin, border and padding properties.
pub(crate) fn open_quote(block: &mut String, rtl: bool) {
    block.push_str(if rtl {
        r#"<blockquote type="cite" dir="rtl" style="margin:0 .8ex 0 0;border-right:1px solid #ccc;padding-right:1ex">"#
    } else {
        r#"<blockquote type="cite" dir="ltr" style="margin:0 0 0 .8ex;border-left:1px solid #ccc;padding-left:1ex">"#
    });
}

/// The quoted fragment and the side for the reply's outer citation rule.
/// Keep `auto` in the HTML even though the rule needs a physical side.
pub(crate) struct QuotedBody {
    pub(crate) html: String,
    pub(crate) rtl: bool,
    /// It has style sheets whose rules aren't on the elements, as it's too big for that.
    pub(crate) unstyled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Ltr,
    Rtl,
    Auto,
}

impl Direction {
    fn attribute(attrs: &[html5ever::Attribute]) -> Option<Self> {
        let value = &attrs.iter().find(|a| a.name.local.as_str() == "dir")?.value;
        if value.eq_ignore_ascii_case("rtl") {
            Some(Self::Rtl)
        } else if value.eq_ignore_ascii_case("ltr") {
            Some(Self::Ltr)
        } else if value.eq_ignore_ascii_case("auto") {
            Some(Self::Auto)
        } else {
            None
        }
    }

    /// A declaration on this element wins over its dir attribute. Read
    /// entire CSS declarations so a semicolon in a URL or string cannot
    /// start a new one. Only the canonical HTML keywords leave this parser.
    fn effective(attrs: &[html5ever::Attribute], parent: Option<Self>) -> Option<Self> {
        let attribute = Self::attribute(attrs);
        let hint = attribute.or(parent);
        let Some(style) = attrs.iter().find(|a| a.name.local.as_str() == "style") else {
            return hint;
        };
        // An explicitly directed body is excluded from html[dir=auto]'s
        // text scan, even if its own CSS then inherits the result.
        let inherited = match parent {
            Some(Self::Auto) if attribute.is_some() => Self::Ltr,
            _ => parent.unwrap_or(Self::Ltr),
        };
        let mut css = cssparser::Parser::new(&style.value);
        let (mut value, mut important) = (hint, false);
        while !css.is_exhausted() {
            let declaration =
                css.parse_until_after::<_, _, ()>(cssparser::Delimiter::Semicolon, |p| {
                    p.expect_ident_matching("direction")?;
                    p.expect_colon()?;
                    let dir = match p.expect_ident()?.to_ascii_lowercase().as_str() {
                        "ltr" | "initial" => Some(Self::Ltr),
                        "rtl" => Some(Self::Rtl),
                        "unset" | "inherit" | "revert" => Some(inherited),
                        "revert-layer" => hint,
                        _ => return Err(cssparser::ParseError::custom(())),
                    };
                    Ok((dir, p.try_parse(cssparser::parse_important).is_ok()))
                });
            if let Ok((dir, priority)) = declaration
                && (priority || !important)
            {
                value = dir;
                important = priority;
            }
        }
        value
    }
}

/// The removed document's direction and the side of the citation rule.
/// A fragment may set the latter on its first block. Its siblings must
/// still inherit the original document's default.
#[derive(Default)]
struct QuoteDirection {
    root: Option<Direction>,
    rule: Option<Direction>,
    // Count levels inside the element whose dir=auto is being resolved.
    // Only the outermost excluded subtree matters, even in very deep mail.
    depth: usize,
    excluded_at: Option<usize>,
}

impl QuoteDirection {
    fn container(&mut self, attrs: &[html5ever::Attribute], parent: Option<Direction>) {
        let root = Direction::effective(attrs, parent);
        *self = Self {
            root,
            rule: root,
            ..Self::default()
        };
    }

    fn start(&mut self, name: &str, attrs: &[html5ever::Attribute]) {
        if self.rule == Some(Direction::Auto) && !void_element(name) {
            if self.excluded_at.is_none()
                && (matches!(name, "bdi" | "textarea") || Direction::attribute(attrs).is_some())
            {
                self.excluded_at = Some(self.depth);
            }
            self.depth += 1;
        } else if self.rule.is_none()
            && matches!(
                name,
                "p" | "div" | "section" | "article" | "blockquote" | "table"
            )
        {
            self.rule = Direction::effective(attrs, None);
        }
    }

    fn end(&mut self) {
        if self.rule != Some(Direction::Auto) {
            return;
        }
        if self.depth == 0 {
            // An auto fragment with no strong text ends here. A later
            // sibling cannot determine the direction of the first block.
            if self.root.is_none() {
                self.rule = Some(Direction::Ltr);
            }
            return;
        }
        self.depth -= 1;
        if self.excluded_at == Some(self.depth) {
            self.excluded_at = None;
        }
    }

    fn text(&mut self, text: &str) {
        if self.rule == Some(Direction::Auto) && self.excluded_at.is_none() {
            use unicode_bidi::{BidiClass, bidi_class};
            if let Some(direction) = text.chars().find_map(|c| match bidi_class(c) {
                BidiClass::L => Some(Direction::Ltr),
                BidiClass::R | BidiClass::AL => Some(Direction::Rtl),
                _ => None,
            }) {
                self.rule = Some(direction);
            }
        } else if self.rule.is_none() && !text.trim().is_empty() {
            self.rule = Some(Direction::Ltr);
        }
    }
}

/// A message's body as it goes inside a reply or forward: what lies within
/// `<body>`, without the head, style sheets, scripts or event handlers, which
/// would otherwise restyle or act in the message quoting it. The sheets' rules
/// stay on the elements they style, and the body's direction, colors and fonts on a
/// `<div>` around the rest, so the original keeps its look.
pub(crate) fn quoted_body(html: &str) -> QuotedBody {
    #[derive(Default)]
    struct Quote {
        output: String,
        in_head: bool,
        skipped: Option<html5ever::LocalName>,
        look: String,
        direction: QuoteDirection,
    }
    struct QuoteSink(RefCell<Quote>);
    impl TokenSink for QuoteSink {
        type Handle = ();
        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            let mut quote = self.0.borrow_mut();
            match token {
                Token::TagToken(tag) => {
                    let name = tag.name.as_str();
                    if tag.kind == TagKind::EndTag {
                        if quote.skipped.as_ref() == Some(&tag.name) {
                            quote.skipped = None;
                        } else if name == "head" {
                            quote.in_head = false;
                        } else if !quote.in_head
                            && !matches!(name, "html" | "body" | "meta" | "base" | "link")
                        {
                            quote.direction.end();
                            quote.output.push_str("</");
                            quote.output.push_str(name);
                            quote.output.push('>');
                        }
                        return TokenSinkResult::Continue;
                    }
                    if matches!(name, "style" | "script" | "title" | "noscript") {
                        quote.skipped = Some(tag.name.clone());
                        return TokenSinkResult::RawData(
                            html5ever::tokenizer::states::RawKind::Rawtext,
                        );
                    }
                    match name {
                        "html" => quote.direction.container(&tag.attrs, None),
                        "head" => quote.in_head = true,
                        "body" => {
                            quote.in_head = false;
                            let parent = quote.direction.root;
                            quote.direction.container(&tag.attrs, parent);
                            quote.look = body_look(&tag.attrs);
                        }
                        "meta" | "base" | "link" => {}
                        _ if quote.in_head => {}
                        _ => {
                            quote.direction.start(name, &tag.attrs);
                            quote.output.push('<');
                            quote.output.push_str(name);
                            for attribute in &tag.attrs {
                                let attribute_name = attribute.name.local.as_str();
                                if attribute_name.starts_with("on") || attribute_name == "srcdoc" {
                                    continue;
                                }
                                quote.output.push(' ');
                                quote.output.push_str(attribute_name);
                                quote.output.push_str("=\"");
                                append_escaped(&mut quote.output, &attribute.value);
                                quote.output.push('"');
                            }
                            quote.output.push('>');
                        }
                    }
                }
                Token::CharacterTokens(text) if quote.skipped.is_none() && !quote.in_head => {
                    quote.direction.text(&text);
                    append_escaped(&mut quote.output, &text);
                }
                _ => {}
            }
            TokenSinkResult::Continue
        }
    }
    let html = &html[..html.floor_char_boundary(html.len().min(MAX_HTML_BYTES))];
    let inlined = inline_style_sheets(html);
    let unstyled = inlined.is_none() && contains_ascii_case_insensitive(html, b"<style");
    let html = inlined.as_deref().unwrap_or(html);
    let sink = QuoteSink(RefCell::new(Quote {
        output: String::with_capacity(html.len()),
        ..Default::default()
    }));
    let tokenizer = Tokenizer::new(sink, Default::default());
    let input = BufferQueue::default();
    input.push_back(html.into());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    let mut quote = tokenizer.sink.0.into_inner();
    let rtl = quote.direction.rule == Some(Direction::Rtl);
    let direction = quote.direction.root.or(rtl.then_some(Direction::Ltr));
    if (direction.is_some() || !quote.look.is_empty()) && !quote.output.trim().is_empty() {
        let mut wrapper = String::from("<div");
        wrapper.push_str(match direction {
            Some(Direction::Ltr) => r#" dir="ltr""#,
            Some(Direction::Rtl) => r#" dir="rtl""#,
            Some(Direction::Auto) => r#" dir="auto""#,
            None => "",
        });
        if !quote.look.is_empty() {
            wrapper.push_str(r#" style=""#);
            append_escaped(&mut wrapper, &quote.look);
            wrapper.push('"');
        }
        wrapper.push('>');
        quote.output.insert_str(0, &wrapper);
        quote.output.push_str("</div>");
    }
    QuotedBody {
        html: quote.output,
        rtl,
        unstyled,
    }
}

/// The addresses of the pictures that HTML holds itself, out of the way while it's read.
pub(crate) struct TakenPictures(Vec<String>);

/// What the short address starts with that stands for a taken picture.
pub(crate) const PICTURE: &str = "cid:flectar-picture-";

pub(crate) fn take_pictures(html: &str) -> (String, TakenPictures) {
    let mut without = String::with_capacity(html.len().min(MAX_INLINED_HTML_BYTES));
    let mut pictures = Vec::new();
    let mut rest = html;
    while let Some(start) = picture_start(rest) {
        let (before, picture) = rest.split_at(start);
        // In quotes, the address may be broken into lines.
        let quote = before.chars().next_back();
        let quote = quote.filter(|character| matches!(character, '"' | '\''));
        let end = picture
            .find(|character: char| match (character, quote) {
                ('<' | '>', _) => true,
                (_, Some(quote)) => character == quote,
                _ => matches!(character, '"' | '\'' | ')') || character.is_ascii_whitespace(),
            })
            .unwrap_or(picture.len());
        without.push_str(before);
        without.push_str(PICTURE);
        without.push_str(&pictures.len().to_string());
        pictures.push(picture[..end].to_owned());
        rest = &picture[end..];
    }
    without.push_str(rest);
    (without, TakenPictures(pictures))
}

/// Where the first picture's address starts, whose scheme and type may be in capitals.
fn picture_start(html: &str) -> Option<usize> {
    const SCHEME: &str = "data";
    let is = |range: std::ops::Range<usize>, wanted: &str| {
        html.get(range)
            .is_some_and(|found| found.eq_ignore_ascii_case(wanted))
    };
    html.match_indices(':').find_map(|(colon, _)| {
        let start = colon.checked_sub(SCHEME.len())?;
        (is(start..colon, SCHEME) && is(colon + 1..colon + 7, "image/")).then_some(start)
    })
}

impl TakenPictures {
    pub(crate) fn addresses(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// Whether they take over [`MAX_INLINED_HTML_BYTES`] more room in `html` than they did
    /// where they came from, as a large one does that a rule of a style sheet gives to many
    /// elements.
    pub(crate) fn have_grown_in(&self, html: &str) -> bool {
        let mut used = 0;
        for piece in html.split(PICTURE).skip(1) {
            let digits = piece
                .find(|character: char| !character.is_ascii_digit())
                .unwrap_or(piece.len());
            let picture = piece[..digits]
                .parse()
                .ok()
                .and_then(|at: usize| self.0.get(at));
            used += picture.map_or(0, String::len);
        }
        used > self.0.iter().map(String::len).sum::<usize>() + MAX_INLINED_HTML_BYTES
    }

    pub(crate) fn put_back(&self, html: &str) -> String {
        let mut pieces = html.split(PICTURE);
        let mut whole = pieces.next().unwrap_or_default().to_owned();
        for piece in pieces {
            let digits = piece
                .find(|character: char| !character.is_ascii_digit())
                .unwrap_or(piece.len());
            match piece[..digits]
                .parse()
                .ok()
                .and_then(|at: usize| self.0.get(at))
            {
                Some(picture) => {
                    whole.push_str(picture);
                    whole.push_str(&piece[digits..]);
                }
                None => {
                    whole.push_str(PICTURE);
                    whole.push_str(piece);
                }
            }
        }
        whole
    }
}

/// `html` with its style sheets' rules copied onto the elements they match,
/// or `None` when it has no sheet or is too big to do that as a reply opens.
pub(crate) fn inline_style_sheets(html: &str) -> Option<String> {
    if !contains_ascii_case_insensitive(html, b"<style") {
        return None;
    }
    if html.len() <= MAX_INLINED_HTML_BYTES {
        return with_styles_inlined(html);
    }
    let (text, pictures) = take_pictures(html);
    if text.len() > MAX_INLINED_HTML_BYTES {
        return None;
    }
    let inlined = with_styles_inlined(&text)?;
    (!pictures.have_grown_in(&inlined)).then(|| pictures.put_back(&inlined))
}

fn with_styles_inlined(html: &str) -> Option<String> {
    // The composer waits for this as it opens. Markup the reader shows as
    // text, such as thousands of nested elements, isn't worth that time.
    if scan(html, false, false).excessive {
        return None;
    }
    css_inline::CssInliner::options()
        // Only the message's own sheets: linked ones are never fetched.
        .link_tags(css_inline::TagHandling::Remove)
        // An element can't have rules such as those of `@media` or `:hover`.
        .keep_uninlined_css(css_inline::KeepUninlinedCss::None)
        // The sheets that define custom properties are left out of the quote.
        .resolve_css_variables(true)
        .minify_css(true)
        .build()
        .inline(html)
        .ok()
}

/// The colors and fonts a message's `<body>` gives all of it, as CSS for a
/// `<div>` around its quote. Its size, spacing and images stay out.
fn body_look(attributes: &[html5ever::Attribute]) -> String {
    let mut look = String::new();
    let mut add = |name: &str, value: &str| {
        look.push_str(name);
        look.push(':');
        look.push_str(value);
        look.push(';');
    };
    // The legacy attributes come first, so the body's own CSS overrides them.
    for attribute in attributes {
        let value = attribute.value.trim();
        let plain = !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'#');
        match attribute.name.local.as_str() {
            "bgcolor" if plain => add("background-color", value),
            "text" if plain => add("color", value),
            _ => {}
        }
    }
    for attribute in attributes {
        if attribute.name.local.as_str() != "style" {
            continue;
        }
        for declaration in attribute.value.split(';') {
            let Some((name, value)) = declaration.split_once(':') else {
                continue;
            };
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            let kept = match name.as_str() {
                "background-color" | "color" | "font-family" | "font-size" | "line-height" => true,
                "background" => !contains_ascii_case_insensitive(value, b"url("),
                _ => false,
            };
            if kept && !value.is_empty() {
                add(&name, value);
            }
        }
    }
    look
}

#[cfg(test)]
mod tests {
    use super::*;
    fn has_remote_images(html: &str) -> bool {
        ScannedHtml::new(html).has_remote_images()
    }
    fn bounded_html(html: &str) -> (String, Option<String>) {
        let scanned = ScannedHtml::new(html);
        let (html, notice) = scanned.bounded();
        (html.into_owned(), notice)
    }
    #[test]
    fn remote_checks_preserve_ascii_case_and_unicode_edges() {
        for value in [
            " HtTpS://test.dev/a ",
            "HTTP:x",
            "//test.dev",
            "éHTTPS:x",
            "https",
            "cid:x",
            "",
        ] {
            let old = value.trim().to_ascii_lowercase();
            assert_eq!(
                is_remote(value),
                old.starts_with("https:") || old.starts_with("http:") || old.starts_with("//")
            );
        }
        // URL parsers drop tabs and line breaks anywhere in an address.
        assert!(is_remote("ht\ntps://test.dev/a"));
        assert!(is_remote("\u{1}\thttps://test.dev/a"));
        for (css, remote) in [
            ("URL(\\68ttp:x)", true),
            ("Url(//test.dev)", true),
            ("background:url( 'HTTPS://test.dev/a.png' )", true),
            ("background:url(\"ht\\9tps://test.dev/a.png\")", true),
            ("@import \"https://test.dev/a.css\";", true),
            ("@import '//test.dev/a.css' screen;", true),
            ("@\\69mport \"https://test.dev/a.css\";", true),
            (
                "@media screen { p { background: url(https://test.dev/a.png) } }",
                true,
            ),
            (
                "background-image: image-set(\"https://test.dev/a.png\" 1x)",
                true,
            ),
            ("url(cid:x)", false),
            ("éURL(HTTPS:x)", false),
            ("url(x) HTTP:y", false),
            ("font-family: \"Segoe UI\", Arial", false),
            ("url", false),
            ("", false),
        ] {
            assert_eq!(css_remote(css), remote, "{css}");
        }
    }
    #[test]
    fn style_sheets_are_judged_whole() {
        // The tokenizer hands a sheet over a line at a time.
        assert!(has_remote_images(
            "<style>\np { background: url(\n  https://test.dev/a.png) }\n</style><p>x</p>"
        ));
        assert!(has_remote_images(
            "<style>\n@import\n  \"https://test.dev/a.css\";\n</style><p>x</p>"
        ));
        assert!(!has_remote_images(
            "<style>\np { color: red }\n</style><p>https://test.dev</p>"
        ));
        // A sheet left open runs to the end.
        assert!(has_remote_images(
            "<p>x</p><style>\n@import\n'//test.dev/a.css'"
        ));
        let nested = format!(
            "<style>{}p{{color:red}}{}</style><p>x</p>",
            "@media screen {\n".repeat(70),
            "}\n".repeat(70)
        );
        assert!(bounded_html(&nested).1.is_some());
    }
    #[test]
    fn quoted_bodies_keep_the_body_and_its_styles_without_head_or_handlers() {
        let html = "<!doctype html><html><head><title>Sale</title><style>p{color:red}</style>\
            <meta charset=utf-8></head><body style=\"margin:0\"><p class=\"lead\" onclick=\"x()\">\
            Hello &amp; <b>welcome</b></p><style>.x{}</style><img src=\"data:image/png;base64,AA\" alt=\"a&quot;b\">\
            <script>alert(1)</script><br></body></html>";
        assert_eq!(
            quoted_body(html).html,
            "<p class=\"lead\" style=\"color:red\">Hello &amp; <b>welcome</b></p><img src=\"data:image/png;base64,AA\" alt=\"a&quot;b\"><br>"
        );
        assert_eq!(
            quoted_body("<div>Fragment</div> text").html,
            "<div>Fragment</div> text"
        );
    }
    #[test]
    fn nested_quotes_keep_their_own_direction_until_the_level_closes() {
        use unicode_bidi::Direction::{Ltr, Rtl};
        let lines = [
            (1, "123"),
            (2, "Ada"),
            (1, "موعد"),
            (0, "Reply"),
            (1, "Pat"),
        ];
        assert_eq!(quote_directions(lines.into_iter()), [Rtl, Ltr, Ltr]);
        let mut depth = 2;
        let mut html = String::new();
        close_quotes(&mut html, &mut depth, 1);
        assert_eq!(depth, 1);
        assert_eq!(html, "</blockquote>");
    }

    #[test]
    fn quote_direction_follows_the_removed_document_elements() {
        for root in [
            "<html dir=RTL><body>",
            "<html dir=ltr><body dir=Rtl>",
            "<html style='direction:rtl'><body dir=ltr style='direction:inherit'>",
            "<html dir=rtl><body dir=ltr style='direction:revert'>",
            "<body dir=rtl style='direction:revert-layer'>",
            "<body dir=ltr style='DIRECTION:rtl!important;direction:ltr'>",
            "<style>body{direction:rtl}</style><body dir=ltr>",
            "<html dir=rtl>",
        ] {
            let body = quoted_body(&format!("{root}<p>123</p>"));
            assert!(body.rtl, "{root}");
            assert_eq!(body.html, r#"<div dir="rtl"><p>123</p></div>"#, "{root}");
        }
        for root in [
            "<html dir=rtl><body dir=ltr>",
            "<body dir=rtl style='direction:ltr'>",
            "<html dir=rtl><body style='direction:initial'>",
            "<body dir=rtl style='direction:revert'>",
            "<html dir=auto><body dir=ltr style='direction:inherit'>",
            r#"<body dir=ltr style='--foo:"x;direction:rtl;y";direction:rtl extra'>"#,
        ] {
            let body = quoted_body(&format!("{root}<p>שלום</p>"));
            assert!(!body.rtl, "{root}");
            assert_eq!(body.html, r#"<div dir="ltr"><p>שלום</p></div>"#, "{root}");
        }
        assert_eq!(
            quoted_body("<body dir='rtl&quot; onclick=bad'>Hello").html,
            "Hello"
        );
        assert!(quoted_body("<body dir=rtl>   ").html.trim().is_empty());
    }

    #[test]
    fn an_automatic_quote_skips_direction_boundaries_and_retains_auto() {
        let body = quoted_body(
            "<html dir=auto><body style='color:red'>123 <bdi>ABC</bdi><textarea>A</textarea>\
             <div dir=ltr><div>first</div>second</div><img dir=ltr><p>مرحبا</p>",
        );
        assert!(body.rtl);
        assert!(
            body.html
                .starts_with(r#"<div dir="auto" style="color:red;">"#)
        );
        assert!(
            body.html
                .contains(r#"<div dir="ltr"><div>first</div>second</div>"#)
        );
        assert!(!quoted_body("<body dir=auto><p dir=rtl>שלום</p>123").rtl);
        assert!(!quoted_body("<p dir=auto>123</p><p>שלום</p>").rtl);
        assert!(quoted_body("<div dir=auto><p dir=ltr>abc</p><p>שלום</p></div>").rtl);
        let fragment = quoted_body("<p dir=rtl>שלום</p><p>Bye</p>");
        assert!(fragment.rtl);
        assert_eq!(
            fragment.html,
            r#"<div dir="ltr"><p dir="rtl">שלום</p><p>Bye</p></div>"#
        );
    }

    #[test]
    fn quoted_outlook_paragraphs_keep_their_spacing_and_font() {
        // Outlook spaces paragraphs only through its style sheet.
        let html = "<html><head><style><!--\np.MsoNormal, li.MsoNormal\n\t{margin:0cm;\n\t\
            font-size:11.0pt;\n\tfont-family:\"Calibri\",sans-serif;}\n--></style></head>\
            <body lang=\"EN-GB\" style=\"word-wrap:break-word\"><div class=\"WordSection1\">\
            <p class=\"MsoNormal\">Hi Maya,<o:p></o:p></p><p class=\"MsoNormal\"><o:p>&nbsp;</o:p></p>\
            </div></body></html>";
        assert_eq!(
            quoted_body(html).html,
            "<div class=\"WordSection1\"><p class=\"MsoNormal\" style=\"margin:0cm;font-size:11.0pt;\
            font-family:'Calibri',sans-serif\">Hi Maya,<o:p></o:p></p><p class=\"MsoNormal\" \
            style=\"margin:0cm;font-size:11.0pt;font-family:'Calibri',sans-serif\"><o:p>\u{a0}</o:p></p></div>"
        );
    }
    #[test]
    fn quotes_keep_the_body_colors_and_fonts_but_not_its_size_or_images() {
        let html = "<html><head><style>body{background:#101820;color:#f0f0f0;font-family:Georgia;\
            height:100%}</style></head><body bgcolor=\"#000000\" text=\"red;position:fixed\" \
            style=\"margin:0;background-image:url(https://t.example/p.gif)\"><p>Dark</p></body></html>";
        assert_eq!(
            quoted_body(html).html,
            "<div style=\"background-color:#000000;background:#101820;color:#f0f0f0;font-family:Georgia;\">\
            <p>Dark</p></div>"
        );
        // A body with nothing but spacing gets no wrapper.
        assert_eq!(
            quoted_body("<body style=\"margin:0\"><p>Light</p></body>").html,
            "<p>Light</p>"
        );
    }
    #[test]
    fn style_sheets_leave_only_the_styles_of_elements() {
        let html = "<html><head><link rel=\"stylesheet\" href=\"https://test.dev/a.css\"><style>\
            :root{--gap:4px}p{color:red;margin:var(--gap)}p.big{color:green!important}\
            a:hover{color:blue}@media (max-width:600px){p{margin:0}}</style>\
            <style media=\"only screen and (max-width:600px)\">p{color:blue}</style></head><body>\
            <p class=\"big\" style=\"color:gray\">One</p><p>Two <a href=\"#\">three</a></p></body></html>";
        assert_eq!(
            inline_style_sheets(html).unwrap(),
            "<html><head></head><body>\
            <p class=\"big\" style=\"margin:4px;color:green !important\">One</p>\
            <p style=\"color:red;margin:4px\">Two <a href=\"#\">three</a></p></body></html>"
        );
    }
    #[test]
    fn deeply_nested_quotes_keep_their_sheets_out() {
        let depth = 50_000;
        let html = format!(
            "<style>p {{ color: red }}</style>{}<p>Deep</p>{}",
            "<div>".repeat(depth),
            "</div>".repeat(depth)
        );
        let quoted = quoted_body(&html).html;
        assert!(quoted.contains("<p>Deep</p>"));
        assert!(!quoted.contains("color"));
    }
    #[test]
    fn style_sheets_of_very_large_messages_are_left_out_of_quotes() {
        let mut html = "<style>p{color:red}</style><p>x</p>".to_owned();
        html.push_str(&"<br>".repeat(MAX_INLINED_HTML_BYTES / 4));
        assert!(quoted_body(&html).html.starts_with("<p>x</p>"));
    }
    #[test]
    fn photos_leave_a_quote_the_look_of_its_style_sheets() {
        let photo = format!(
            "data:image/jpeg;base64,{}",
            "A".repeat(MAX_INLINED_HTML_BYTES)
        );
        let html = format!("<style>p{{color:red}}</style><p>x</p><img src=\"{photo}\">");
        let quoted = quoted_body(&html);
        assert!(!quoted.unstyled);
        assert!(quoted.html.contains("style=\"color:"), "its look");
        assert!(quoted.html.contains(&format!("src=\"{photo}\"")));

        // A small one can be there as often as a rule gives it to a line.
        let small = format!("data:image/png;base64,{}", "B".repeat(1000));
        let html = format!(
            "<style>p{{background:url({small})}}</style><p>x</p><p>y</p><img src=\"{photo}\">"
        );
        let quoted = quoted_body(&html);
        assert!(!quoted.unstyled);
        assert_eq!(quoted.html.matches(&small).count(), 2);
        assert_eq!(quoted.html.matches(&photo).count(), 1);

        // A large one would make the quote too long.
        let html = format!("<style>p{{background:url({photo})}}</style><p>x</p><p>y</p>");
        let quoted = quoted_body(&html);
        assert!(quoted.unstyled);
        assert!(quoted.html.len() < photo.len());
    }
    #[test]
    fn escaping_reserves_only_the_final_unicode_output() {
        let text = "<&\"é👩‍🚀>".repeat(10_000);
        let escaped = escape(&text);
        assert_eq!(escaped, "&lt;&amp;&quot;é👩‍🚀&gt;".repeat(10_000));
        assert_eq!(escaped.capacity(), escaped.len());
    }
    #[test]
    fn remote_and_export_scans_do_not_retain_recovery_text() {
        let html = format!(
            "<p>{}</p><img src='https://example.test/a'>",
            "é".repeat(500_000)
        );
        let remote = scan(&html, false, false);
        assert!(remote.remote);
        assert_eq!(remote.text.capacity(), 0);
        let export = scan(&html, true, false);
        assert!(export.export.contains("é"));
        assert_eq!(export.text.capacity(), 0);
        assert_eq!(scan(&html, false, true).text.len(), MAX_TEXT_BYTES);
    }
    #[test]
    fn generated_css_precision_and_identifiers_are_not_complexity() {
        for css in [
            "width:33.333333333333336%;max-width:172.89473684210526px",
            ".mj-column-per-33-333333333333336 { width:33.333333333333336% !important }",
            "background:url(https://example.test/12345678901234567890.png)",
            "background:url('https://example.test/12345678901234567890.png')",
            "content:'12345678901234567890'; /* ((([[[ 999999999999999 */",
            "max-width:NaNpx;padding:auto;font-size:max(16px,1rem)",
        ] {
            assert!(!excessive_css(css), "{css}");
        }
        for css in [
            "width:100000000px",
            "width:1e12px",
            "width:1e999px",
            "width:100000000%",
            "grid-template-columns:repeat(513,1px)",
            "@media screen { .grid {grid-template-columns:RePeAt(1000000,1px)} }",
        ] {
            assert!(excessive_css(css), "{css}");
        }
        assert!(excessive_css(&format!(
            "width:{}1px{}",
            "calc(".repeat(70),
            ")".repeat(70)
        )));
    }

    #[test]
    fn outlook_mso_identifiers_are_allowed_without_relaxing_real_sizes() {
        for css in [
            "@list l0 { mso-list-id:1050416063; mso-list-type:hybrid; \
             mso-list-template-ids:-1229866852 67698689 67698691; }",
            "@list l0:level1 { mso-level-number-format:bullet; \
             mso-level-tab-stop:none; mso-level-number-position:left; }",
            "@font-face { font-family:Calibri; \
             mso-font-signature:-536868097 1342185563 32 0 415 0; }",
            "MSO-LIST-ID: 1050416063",
            "mso-list-id: 1050416063 !important",
            "mso-list-id /* comment */ : 1050416063",
            ";; mso-list-id: 1050416063",
            "mso-list-id:1050416063",
            "mso-é: 1050416063",
        ] {
            assert!(!excessive_css(css), "{css}");
        }
        for css in [
            "mso-list-id: 100000000px",
            "mso-list-id: 100000000%",
            "mso-list-id: 1e999",
            "mso-list-id: -1e999",
            "mso-list-id: repeat(513, 1px)",
            "mso-list-id: calc(100000000)",
            "mso-list-id: (100000000)",
            "mso-list-id: { width: 100000000 }",
            "mso-foo:nth-child(100000000)",
            "mso-foo bar: 100000000",
            "@list l0 { mso-list-id: 1050416063; width: 100000000",
            "mso-list-id: 1050416063; width: 100000000px",
            "mso-list-id: 1050416063; line-height: 100000000",
            "line-height: mso-list-id: 100000000",
            "mso-foo:hover { line-height: 100000000 }",
            "mso-: 1050416063",
        ] {
            assert!(excessive_css(css), "{css}");
        }
        assert!(excessive_css(&format!(
            "mso-list-id:{}1{}",
            "calc(".repeat(70),
            ")".repeat(70)
        )));
    }

    #[test]
    fn outlook_list_email_renders_as_html_unless_real_size_is_excessive() {
        let outlook_css = "@list l0 { mso-list-id:1050416063; mso-list-type:hybrid; \
             mso-list-template-ids:-1229866852 67698689 67698691; } \
             @font-face { mso-font-signature:-536868097 1342185563 32 0 415 0; }";
        let html = format!(
            "<html><head><style>{outlook_css}</style></head>\
             <body><ul><li>First item</li><li>Second item</li></ul></body></html>"
        );
        let (bounded, notice) = bounded_html(&html);
        assert!(notice.is_none(), "{notice:?}");
        assert_eq!(bounded, html);

        let excessive = format!(
            "<html><head><style>{outlook_css} div {{ width: 100000000px; }}</style></head>\
             <body><ul><li>First item</li></ul><div>Oversized</div></body></html>"
        );
        assert!(bounded_html(&excessive).1.is_some());

        let inline = "<p style='mso-list-id:1050416063'>List item</p>";
        assert!(bounded_html(inline).1.is_none());
    }

    #[test]
    fn marketing_templates_keep_html_and_recovery_starts_with_content() {
        for html in [
            include_str!("../resources/test-emails/revolut-precision.html"),
            include_str!("../resources/test-emails/mailersend-precision.html"),
        ] {
            let (bounded, notice) = bounded_html(html);
            assert!(notice.is_none(), "{notice:?}");
            assert_eq!(bounded, html);
        }
        let html = format!(
            "<body>{}<div style='width:1e12px'>Visible recovery</div>{}<p>Second paragraph</p></body>",
            "\n ".repeat(500),
            "\n ".repeat(500)
        );
        let (bounded, notice) = bounded_html(&html);
        assert!(notice.is_some());
        assert!(
            bounded.contains(">Visible recovery\n\n Second paragraph"),
            "{bounded}"
        );
        assert!(bounded.len() < 250);
        assert!(fallback(&html).starts_with("Visible recovery"));
    }

    fn printed(pictures: Pictures) -> PrintedPage<'static> {
        PrintedPage {
            title: "Plans <1>",
            head: "<p id=head>From: Ada</p>",
            pictures,
        }
    }

    /// The message on a printed page.
    fn in_shadow_root(page: &str) -> &str {
        let (_, message) = page
            .split_once("<template shadowrootmode=\"open\">")
            .unwrap();
        message.split_once("</template>").unwrap().0
    }

    #[test]
    fn a_printed_message_has_its_head_and_the_pictures_its_reader_shows() {
        let picture = Picture {
            data: "data:image/png;base64,AAAA".into(),
            width: 300,
        };
        let pictures = Pictures::from([("https://example.com/a.png?x=1&y=2".to_owned(), picture)]);
        let html = "<picture><source srcset='https://example.com/a.webp'>\
             <img src='https://example.com/a.png?x=1&amp;y=2' srcset='https://example.com/b.png 2x' \
             loading=lazy onerror='bad()' alt='A &quot;plan&quot;'></picture>\
             <img src='https://example.com/a.png?x=1&amp;y=2' width=40>\
             <img src='https://example.com/not-shown.png'>";
        let page = print_html(html, printed(pictures));
        assert!(page.contains("<title>Plans &lt;1&gt;</title>"));
        assert!(page.contains("<p id=head>From: Ada</p><div "));
        assert!(page.contains(
            "<picture><img src=\"data:image/png;base64,AAAA\" alt=\"A &quot;plan&quot;\" width=\"300\"></picture>"
        ));
        assert!(page.contains("<img src=\"data:image/png;base64,AAAA\" width=\"40\">"));
        assert!(page.contains("<img src=\"https://example.com/not-shown.png\">"));
        // The browser gets the message as it is.
        let browser = export_html(html);
        assert!(browser.contains("srcset=") && !browser.contains("AAAA"));
        assert!(!browser.contains("<title>"));
    }

    #[test]
    fn a_printed_messages_styles_stay_with_it() {
        let html = "<html class=mail style='font-size: 20px'><head><style>\
             :root { --ink: #223344 } html, body { height: 10px; overflow: hidden } \
             html.mail body { font-weight: 700 } body > p { color: var(--ink) }</style></head>\
             <body bgcolor=white onload='bad()' style='font-family: \"Some Font\"'>\
             <p>Hello</p><i style='color: #223344'>Ink</i></body></html>";
        let page = print_html(html, printed(Pictures::new()));
        let (before, _) = page.split_once("<template ").unwrap();
        let (_, after) = page.split_once("</template>").unwrap();
        assert!(before.contains("<body bgcolor=\"white\" style=\"margin:0\"><p id=head>"));
        assert!(before.ends_with(&format!("<div style=\"{PRINTED_PLACE}\"><printed-message>")));
        assert!(!before.contains("<style"));
        let script = format!("</printed-message></div><script>{PRINT}</script></body></html>");
        assert_eq!(after, script);

        let message = in_shadow_root(&page);
        assert!(message.contains("<printed-body bgcolor=\"white\" style=\"font-family: &quot;"));
        assert!(!message.contains("bad()"));
        let mut document = blitz_html::HtmlDocument::from_html(message, Default::default());
        document.resolve(0.0);
        let style = |selector: &str| {
            let node = document.query_selector(selector).unwrap();
            let node = document.get_node(node.unwrap_or_else(|| panic!("{selector} in {message}")));
            node.unwrap().primary_styles().unwrap().clone()
        };
        let text = style("printed-html.mail > printed-body > p");
        assert_eq!(text.clone_font_weight().value(), 700.0);
        assert_eq!(text.clone_font_size().computed_size().px(), 20.0);
        let ink = style("i").clone_color();
        assert_eq!(text.clone_color(), ink);
        for element in ["printed-html", "printed-body"] {
            assert!(style(element).clone_height().is_auto(), "{element}");
        }

        // A message can leave these elements out, and its styles name them still.
        let part = print_html(
            "<style>body{color:red}</style><p>Hello</p>",
            printed(Pictures::new()),
        );
        assert!(in_shadow_root(&part).ends_with(
            "<printed-html printed-root><printed-body><style>printed-body{color:red}</style>\
             <p>Hello</p></printed-body></printed-html>"
        ));
        assert!(!export_html(html).contains("printed-"));
    }

    #[test]
    fn a_printed_message_has_only_blocks_around_it() {
        let page = print_html("<p>Hello</p>", printed(Pictures::new()));
        // The document here has no shadow roots, so the host's rules name the element itself.
        let message = in_shadow_root(&page).replace(":host", "printed-message");
        let html = format!("<printed-message>{message}</printed-message>");
        let mut document = blitz_html::HtmlDocument::from_html(&html, Default::default());
        document.resolve(0.0);
        for element in ["printed-message", "printed-html", "printed-body"] {
            let node = document.query_selector(element).unwrap().unwrap();
            let style = document.get_node(node).unwrap().primary_styles().unwrap();
            assert!(!style.clone_display().is_inline_flow(), "{element}");
        }
    }

    #[test]
    fn a_printed_sheet_names_the_messages_own_page() {
        for (css, expected) in [
            (
                "html,BODY{color:red}",
                "printed-html,printed-body{color:red}",
            ),
            (
                "html.a body#b>p{x:y}:root:not(body *){x:y}",
                "printed-html.a printed-body#b>p{x:y}[printed-root]:not(printed-body *){x:y}",
            ),
            (
                "@media print{body:hover{x:y}@layer a{html{x:y}}}body{x:y}",
                "@media print{printed-body:hover{x:y}@layer a{printed-html{x:y}}}printed-body{x:y}",
            ),
            (
                "@import url(a.css);body{x:y}",
                "@import url(a.css);printed-body{x:y}",
            ),
            ("<!-- body{x:y} -->", "<!-- printed-body{x:y} -->"),
            (
                "@scope (body) to (.body){p{x:y}}",
                "@scope (printed-body) to (.body){p{x:y}}",
            ),
        ] {
            assert_eq!(printed_sheet(css), expected);
        }
        for css in [
            ".body,#html,[body],body-x,.root{color:red}",
            "p{grid-area:body;content:'body'}",
            "@font-face{font-family:body}@keyframes body{from{x:y}}",
            "/* body{} */",
        ] {
            assert_eq!(printed_sheet(css), css);
        }
    }

    #[test]
    fn a_printed_message_leaves_the_paper_to_the_person() {
        for (css, expected) in [
            (
                "@page{margin:0}p{color:red}",
                "@not-printed{margin:0}p{color:red}",
            ),
            (
                "@PAGE Part:first {size:a5}",
                "@not-printed Part:first {size:a5}",
            ),
            ("@p\\61ge{margin:0}", "@not-printed{margin:0}"),
            ("@page;p{}", "@not-printed;p{}"),
            (
                "@media print{@page{size:a5}}",
                "@media print{@not-printed{size:a5}}",
            ),
            (
                "@supports (color:red){@media print{@page{size:a5}}}",
                "@supports (color:red){@media print{@not-printed{size:a5}}}",
            ),
            (
                "@layer a{@page{size:a5}}",
                "@layer a{@not-printed{size:a5}}",
            ),
            (
                "@container (width>1px){@scope (p){@page{size:a5}}}",
                "@container (width>1px){@scope (p){@not-printed{size:a5}}}",
            ),
            (
                "div{@page{size:a5}color:red}",
                "div{@not-printed{size:a5}color:red}",
            ),
            // Sheets that are broken or cut off.
            (
                "p{color:red}}@page{size:a5",
                "p{color:red}}@not-printed{size:a5",
            ),
            ("p{(]@page{size:a5}", "p{(]@not-printed{size:a5}"),
            (
                "p::after{content:'a\n}@page{size:a5}",
                "p::after{content:'a\n}@not-printed{size:a5}",
            ),
            ("a{b:url(x y)}@page{", "a{b:url(x y)}@not-printed{"),
        ] {
            assert_eq!(printed_sheet(css), expected);
        }
        for css in [
            "p::after{content:'@page{size:a5}'}",
            "p::after{content:\"@page",
            "/* @page{size:a5} */p{color:red}",
            "p{color:red}/* @page",
            "a{background:url(@page{size:a5})}",
            "@page-like{color:red}@media print{.page{page:Part}}",
            "\u{feff}p { font-family : 'Ünï' }\r\n<!-- .a{} -->",
            "",
        ] {
            assert_eq!(printed_sheet(css), css);
        }
        // Deeper than the parser goes.
        let deep = "@media print{".repeat(200);
        assert_eq!(
            printed_sheet(&format!("{deep}@page{{size:a5}}")),
            format!("{deep}@not-printed{{size:a5}}")
        );

        // The tokenizer hands a sheet over in parts.
        let html = "<style>@media print {\n@page\n{ size: a5 }\n}\np { color: red }</style>\
             <p>Hello</p><style>@page { size: a5 }";
        let page = print_html(html, printed(Pictures::new()));
        assert!(page.contains(
            "<style>@media print {\n@not-printed\n{ size: a5 }\n}\np { color: red }</style>"
        ));
        assert!(page.contains("<style>@not-printed { size: a5 }"));
        assert!(!page.contains("@page"));
        assert!(export_html(html).contains("@page\n{ size: a5 }"));
    }

    #[test]
    fn browser_and_print_exports_retain_message_and_inline_directions() {
        let html = "<html dir=rtl><body dir=ltr onload='unexpected()'>\
                    <p dir=auto>موعد <bdi dir=ltr>Ada!</bdi></p>\
                    <p dir=rtl>שלום</p><script>unexpected()</script></body></html>";
        for print in [false, true] {
            let exported = if print {
                print_html(html, printed(Pictures::new()))
            } else {
                export_html(html)
            };
            assert!(!exported.contains("unexpected"));
            assert!(exported.contains("img-src data:"));
            assert_eq!(exported.contains("print()"), print);
            let (exported, page) = if print {
                (in_shadow_root(&exported).to_owned(), "printed-")
            } else {
                (exported, "")
            };
            let doc = blitz_html::HtmlDocument::from_html(&exported, Default::default());
            for selector in [
                format!("{page}html[dir=rtl] > {page}body[dir=ltr] > p[dir=auto] > bdi[dir=ltr]"),
                format!("{page}body > p[dir=rtl]"),
            ] {
                assert!(
                    doc.query_selector(&selector).unwrap().is_some(),
                    "{exported}"
                );
            }
        }
    }

    #[test]
    fn limits_and_export_policy() {
        let html = format!("{}text{}", "<div>".repeat(100), "</div>".repeat(100));
        assert!(bounded_html(&html).1.is_some());
        let exported = export_html(
            "<meta http-equiv='refresh' content='0;url=https://evil.test'><p>Hello</p><script>bad()</script>",
        );
        assert!(!exported.contains("refresh"));
        assert!(!exported.contains("bad()"));
        assert!(exported.contains("img-src data:"));
        assert!(has_remote_images(
            "<img src='&#104;ttps://example.com/a.png'>"
        ));
        assert!(!has_remote_images("<a href='https://example.com'>link</a>"));
        let huge = "é".repeat(MAX_TEXT_BYTES);
        let result = scan(&huge, false, true);
        assert!(result.truncated);
        assert!(result.text.len() <= MAX_TEXT_BYTES);
        assert!(bounded_html(&huge).1.unwrap().contains("display limit"));
        assert!(
            bounded_html("<table><tr><td colspan='1000000'>Large span</td></tr></table>")
                .1
                .is_some()
        );
        assert!(bounded_html("<div style='display:grid;grid-template-columns:repeat(1000000,1px)'>Large grid</div>").1.is_some());
        let print = |html: &str| print_html(html, printed(Pictures::new()));
        assert!(print("<p>Print</p>").contains("script-src 'sha256-"));
        assert!(!print("<body onload='steal()'><script>steal()</script>").contains("steal()"));
    }
}
