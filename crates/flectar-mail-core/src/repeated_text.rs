//! Which end of a message repeats an earlier message of its conversation, as
//! a reply does that carries the message it answers below its own text. The
//! reader folds that end away.
//!
//! Marks in the HTML can't tell it alone: mail programs give a forwarded
//! message the same ones, people write between the lines of a quote, and a
//! sender can put them around anything. So the end has to be one whole quote,
//! from its first word on, and to repeat without a gap a message that is
//! stored on this device, from that one's first word to the end of a line of
//! it. How the text is marked is compared too, and in doubt the end is no
//! repeated one.

use crate::Core;
use crate::db::repo;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;
use crate::mime::flowed::quote_marks;
use crate::mime::{is_forward_subject, own_html};
use crate::models::{Address, MessageDetail};
use crate::translate::document::{Element, Node, parse};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The class of a message shown inside another's body
/// ([`crate::mime::with_messages`]). It came as a file, so it is no quote.
pub const EMBEDDED_CLASS: &str = "flectar-embedded-message";

/// How many messages before this one are looked at, how many of their bodies
/// are compared, the newest first, and how many bytes those have together.
/// A longer body isn't compared either.
const EARLIER_MESSAGES: i64 = 50;
const EARLIER_BODIES: usize = 10;
const MOST_BYTES: usize = 512 * 1024;
/// No further body is compared after this long.
const LONGEST_SEARCH: Duration = Duration::from_millis(100);

/// Stands for a picture among the characters of a message, and these two
/// around how the text after them is marked.
const PICTURE: char = '\u{fffc}';
const MARKS: char = '\u{e000}';
const MARKS_END: char = '\u{e001}';

/// What tells a piece of text from the same words elsewhere.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Marks {
    struck: bool,
    inserted: bool,
    highlighted: bool,
    bold: bool,
    underlined: bool,
    /// Above the line, or below it.
    raised: Option<bool>,
    /// None for the usual black.
    color: Option<Rgb>,
    background: Option<Arc<str>>,
    link: Option<Arc<str>>,
    /// It may not show, or not as it is written.
    hidden: bool,
}

type Rgb = [u8; 3];

/// An element that [`ComparedText::open`] opened, to close it with.
pub struct Opened {
    marks: Marks,
    line: bool,
    quote: bool,
    header: bool,
    forward: Option<usize>,
}

/// The text of a message in the form in which a message and its quote are the
/// same. White space is left out, but for a space between two digits, as mail
/// programs set lines anew, and so are characters nobody sees. Typographic quotation marks, dashes and
/// ellipses are read as the plain ones some programs turn them into. All else
/// is kept: cells, pictures and how text is marked, too. Programs give a whole
/// quote a color of its own, so a color counts where it changes within one.
///
/// The core reads stored HTML into it and the reader its document, element by
/// element, so that both find the same place.
#[derive(Clone, Debug, Default)]
pub struct ComparedText {
    text: String,
    marks: Marks,
    /// The marks of the last character, and of each stretch of text by where
    /// it begins.
    written: Marks,
    stretches: Vec<(usize, Marks)>,
    /// The color that the quote, or the message, began with.
    base: Rgb,
    marks_changed: bool,
    last: Option<char>,
    line_start: bool,
    space: bool,
    cells: usize,
    quotes: usize,
    /// A quote opened, and has no text yet.
    quote_opened: bool,
    /// Where the first line of the quote begins, while it is read.
    first_line: Option<usize>,
    /// Where quotes begin, and where lines end.
    quote_starts: Vec<usize>,
    line_ends: Vec<usize>,
    /// A header that some programs put before what they quote was read.
    after_header: bool,
    /// Where the last character that no quote holds ends.
    unquoted_end: usize,
    /// Where each forward's own element begins and ends.
    forwards: Vec<(usize, usize)>,
    /// The first and the last character that may not show.
    hidden: Option<(usize, usize)>,
    /// A style sheet may change what the text says.
    restyled: bool,
}

impl ComparedText {
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Text of an HTML document. Returns where the first character of it that
    /// counts is.
    pub fn push_text(&mut self, text: &str) -> Option<usize> {
        let mut first = None;
        for c in text.chars() {
            if c.is_whitespace() {
                self.space = true;
                continue;
            }
            if !invisible(c) {
                let at = self.push(c);
                first.get_or_insert(at);
            }
        }
        first
    }

    fn push(&mut self, c: char) -> usize {
        let mut begins = std::mem::take(&mut self.quote_opened);
        let opened = begins;
        if self.line_start {
            if self.last.is_some() {
                self.line_ends.push(self.text.len());
            }
            if let Some(first) = self.first_line.take() {
                begins |= is_attribution(&self.text[first..]);
            }
        }
        if let Some(last) = self.last {
            if self.cells > 0 {
                self.text.extend(std::iter::repeat_n('\t', self.cells));
            } else if self.space && last.is_numeric() && c.is_numeric() {
                self.text.push(' ');
            }
        }
        if begins || self.marks_changed || self.last.is_none() {
            self.mark(begins);
        }
        let at = self.text.len();
        if begins {
            self.quote_starts.push(at);
        }
        if opened {
            self.first_line = Some(at);
        }
        if self.written.hidden {
            self.hidden = Some((self.hidden.map_or(at, |(first, _)| first), at));
        }
        let at = self.text.len();
        match c {
            '\u{2018}'..='\u{201b}' => self.text.push('\''),
            '\u{201c}'..='\u{201f}' => self.text.push('"'),
            '\u{2010}'..='\u{2015}' => self.text.push('-'),
            '…' => self.text.push_str("..."),
            MARKS | MARKS_END => self.text.push(char::REPLACEMENT_CHARACTER),
            c => self.text.push(c),
        }
        self.last = Some(c);
        self.line_start = false;
        self.space = false;
        self.cells = 0;
        if self.quotes == 0 && !self.after_header {
            self.unquoted_end = self.text.len();
        }
        at
    }

    /// Writes how the next character is marked, if that changes there.
    fn mark(&mut self, begins: bool) {
        let color = self.marks.color.unwrap_or_default();
        let recolored = (begins || self.last.is_none()) && color != self.base;
        if recolored {
            self.base = color;
        }
        let marks = Marks {
            color: (color != self.base).then_some(color),
            hidden: self.marks.hidden || self.marks.are_unreadable(),
            ..self.marks.clone()
        };
        if self.last.is_none() || recolored || marks != self.written {
            if self.last.is_some() {
                self.text.push(MARKS);
                if recolored {
                    self.text.push_str(&format!("{color:?}"));
                }
                self.text.push_str(&marks.words());
                self.text.push(MARKS_END);
            }
            self.stretches.push((self.text.len(), marks.clone()));
            self.written = marks;
        }
        self.marks_changed = false;
    }

    /// An element begins. `attribute` gives its attributes, and `content` the
    /// text in it, which is asked for only when it matters. Returns where a
    /// picture counts, too.
    pub fn open<'a>(
        &mut self,
        name: &str,
        attribute: impl Fn(&str) -> Option<&'a str>,
        content: impl Fn() -> String,
    ) -> (Opened, Option<usize>) {
        let has_class = |classes: &[&str]| {
            attribute("class").is_some_and(|value| {
                value
                    .split_ascii_whitespace()
                    .any(|class| classes.contains(&unprefixed(class)))
            })
        };
        let id = unprefixed(attribute("id").unwrap_or_default());
        let style = attribute("style").unwrap_or_default();
        let opened = Opened {
            marks: self.marks.clone(),
            line: !is_inline(name),
            quote: name == "blockquote"
                || has_class(&[
                    "flectar-quote",
                    "gmail_quote",
                    "gmail_quote_container",
                    "yahoo_quoted",
                ])
                || matches!(
                    id,
                    "OLK_SRC_BODY_SECTION" | "mail-editor-reference-message-container"
                ),
            header: matches!(id, "divRplyFwdMsg" | "appendonsend")
                || (top_border(style) && content().matches([':', '：']).count() >= 3),
            forward: has_class(&["flectar-forward", "moz-forward-container"])
                .then_some(self.text.len()),
        };
        if opened.line {
            self.line_start = true;
            self.space = true;
        }
        self.cells += usize::from(matches!(name, "td" | "th"));
        self.quotes += usize::from(opened.quote);
        self.quote_opened |= opened.quote;
        match name {
            "s" | "strike" | "del" => self.marks.struck = true,
            "ins" => self.marks.inserted = true,
            "mark" => self.marks.highlighted = true,
            "b" | "strong" | "th" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.marks.bold = true;
            }
            "u" => self.marks.underlined = true,
            "sup" => self.marks.raised = Some(true),
            "sub" => self.marks.raised = Some(false),
            // A closed section, and text turned around.
            "details" => self.marks.hidden |= attribute("open").is_none(),
            "bdo" => self.marks.hidden = true,
            "a" => {
                if let Some(address) = attribute("href") {
                    self.marks.link = link(address, &content());
                }
            }
            _ => {}
        }
        self.marks.hidden |= attribute("hidden").is_some();
        self.marks.style(style, matches!(name, "html" | "body"));
        if let Some(color) = attribute("color") {
            self.marks.color(color);
        }
        if name != "body" {
            for name in ["bgcolor", "background"] {
                if let Some(background) = attribute(name).and_then(background) {
                    self.marks.background = background;
                }
            }
        }
        self.marks_changed |= self.marks != opened.marks;
        let picture = is_picture(name).then(|| self.push(PICTURE));
        (opened, picture)
    }

    pub fn close(&mut self, opened: Opened) {
        self.marks_changed |= self.marks != opened.marks;
        self.marks = opened.marks;
        if opened.line {
            self.line_start = true;
            self.space = true;
        }
        if opened.quote {
            self.quotes -= 1;
            self.quote_opened = false;
            self.first_line = None;
        }
        if opened.header {
            self.after_header = true;
            self.quote_opened = true;
        }
        if let Some(start) = opened.forward {
            self.forwards.push((start, self.text.len()));
        }
    }

    /// Of a body's HTML, up to the messages shown inside it.
    fn of_html(html: &str) -> Option<Self> {
        let tree = parse(html)?;
        let mut text = Self {
            restyled: is_restyled(&tree),
            ..Self::default()
        };
        text.collect(&tree);
        Some(text)
    }

    /// Of a plain text body, whose quoted lines begin with ">". Its lines can
    /// be broken anywhere, so only an empty one, or one of another depth, ends
    /// the one before.
    fn of_text(text: &str) -> Self {
        let mut compared = Self::default();
        for line in text.lines() {
            let (depth, line) = quote_marks(line);
            let blank = line.trim().is_empty();
            compared.line_start |= blank || depth != compared.quotes;
            compared.space = true;
            if blank && depth == 0 {
                continue;
            }
            if depth != compared.quotes {
                compared.quote_opened = depth > compared.quotes;
                compared.quotes = depth;
            }
            compared.push_text(line);
        }
        compared
    }

    /// Returns false once a message shown inside this one begins.
    fn collect(&mut self, element: &Element) -> bool {
        let attribute = |name: &str| {
            element
                .attrs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        if is_hidden(&element.name) {
            return true;
        }
        if is_embedded(attribute("class")) {
            return false;
        }
        let (opened, _) = self.open(&element.name, attribute, || content(element));
        let whole = element.children.iter().all(|child| match child {
            Node::Text(text) => {
                self.push_text(text);
                true
            }
            Node::Element(inner) => self.collect(inner),
        });
        self.close(opened);
        whole
    }

    fn marks_at(&self, at: usize) -> Option<&Marks> {
        let next = self.stretches.partition_point(|&(start, _)| start <= at);
        self.stretches[..next].last().map(|(_, marks)| marks)
    }

    /// Whether the text from `start` on is one quote of the first `length`
    /// bytes of `earlier`, which begin with the same marks. Neither may hold
    /// text that doesn't show, a forward isn't a quote, and what a picture
    /// shows isn't compared.
    fn quotes_from(&self, start: usize, earlier: &Self, length: usize) -> bool {
        self.quote_starts.binary_search(&start).is_ok()
            && start >= self.unquoted_end
            && (length == earlier.text.len() || earlier.line_ends.binary_search(&length).is_ok())
            && self.marks_at(start) == earlier.marks_at(0)
            && self.hidden.is_none_or(|(_, last)| last < start)
            && earlier.hidden.is_none_or(|(first, _)| first >= length)
            && !self.text[start..].contains(PICTURE)
            && !self
                .forwards
                .iter()
                .any(|&(from, to)| from <= start && start < to)
            && !names_forward(&self.text[..start])
    }
}

impl Marks {
    fn words(&self) -> String {
        let mut words = String::new();
        for (is, word) in [
            (self.struck, 's'),
            (self.inserted, 'i'),
            (self.highlighted, 'h'),
            (self.bold, 'b'),
            (self.underlined, 'u'),
            (self.raised == Some(true), '^'),
            (self.raised == Some(false), '_'),
        ] {
            if is {
                words.push(word);
            }
        }
        if let Some(color) = self.color {
            words.push_str(&format!("{color:?}"));
        }
        words.push_str(self.background.as_deref().unwrap_or_default());
        words.push(' ');
        words.push_str(self.link.as_deref().unwrap_or_default());
        words
    }

    /// What an element's `style` sets. The background of the whole page marks
    /// nothing in it.
    fn style(&mut self, style: &str, page: bool) {
        // Ways to write a property that this doesn't read.
        self.hidden |= ["/*", "\\", "var("].iter().any(|sign| style.contains(sign));
        for (property, value) in declarations(style) {
            self.hidden |= hides(&property, &value);
            match property.as_str() {
                "text-decoration" | "text-decoration-line" => {
                    self.struck |= value.contains("line-through");
                    self.underlined |= value.contains("underline");
                }
                "font-weight" => {
                    self.bold = value.starts_with("bold")
                        || value.parse::<f32>().is_ok_and(|weight| weight >= 600.0);
                }
                "font" => self.bold = value.contains("bold"),
                "vertical-align" => match value.as_str() {
                    "super" => self.raised = Some(true),
                    "sub" => self.raised = Some(false),
                    _ => {}
                },
                "color" => self.color(&value),
                "background" | "background-color" | "background-image" if !page => {
                    if let Some(background) = background(&value) {
                        self.background = background;
                    }
                }
                _ => {}
            }
        }
    }

    fn color(&mut self, value: &str) {
        match color(value) {
            Color::Same => {}
            Color::Is(color) => self.color = Some(color),
            Color::Unknown => self.hidden = true,
        }
    }

    /// Whether the text has nearly the color of what is behind it.
    fn are_unreadable(&self) -> bool {
        let behind = match self.background.as_deref() {
            None => [255; 3],
            Some(background) => {
                let known = background.split(' ').find_map(|word| match color(word) {
                    Color::Is(color) => Some(color),
                    _ => None,
                });
                match known {
                    Some(color) => color,
                    None => return self.color.is_some(),
                }
            }
        };
        near(self.color.unwrap_or_default(), behind)
    }
}

fn near(one: Rgb, other: Rgb) -> bool {
    let apart: u16 = one
        .iter()
        .zip(other)
        .map(|(&one, other)| u16::from(one.abs_diff(other)))
        .sum();
    apart < 90
}

/// The declarations of a style, in lower case.
fn declarations(style: &str) -> impl Iterator<Item = (String, String)> {
    style.split(';').filter_map(|declaration| {
        let (property, value) = declaration.split_once(':')?;
        let value = value.to_ascii_lowercase().replace("!important", "");
        Some((
            property.trim().to_ascii_lowercase(),
            value.trim().to_owned(),
        ))
    })
}

/// Whether a declaration can keep text from being seen, or turn it around.
fn hides(property: &str, value: &str) -> bool {
    let sizes = || {
        value
            .split([' ', '/', ','])
            .filter_map(|word| {
                let unit = word.find(|c: char| c.is_ascii_alphabetic() || c == '%');
                let (number, unit) = word.split_at(unit.unwrap_or(word.len()));
                number.parse::<f32>().ok().map(|number| (number, unit))
            })
            .collect::<Vec<_>>()
    };
    let is_zero = || sizes().iter().any(|&(size, _)| size == 0.0);
    let is_tiny = || {
        sizes().iter().any(|&(size, unit)| match unit {
            "px" | "pt" => size < 5.0,
            "em" | "rem" => size < 0.4,
            "%" => size < 40.0,
            _ => size == 0.0,
        })
    };
    match property {
        "display" => value.contains("none"),
        "visibility" => value != "visible",
        "opacity" => sizes()
            .first()
            .is_none_or(|&(opacity, unit)| opacity < if unit == "%" { 50.0 } else { 0.5 }),
        "font-size" | "font" => value.contains('(') || is_tiny(),
        "height" | "max-height" | "max-width" => is_zero(),
        "line-height" => value.starts_with('0') && is_zero(),
        "position" => matches!(value, "absolute" | "fixed"),
        "text-indent" | "margin" | "margin-left" | "margin-top" | "left" | "top" => {
            sizes().iter().any(|&(size, _)| size <= -100.0)
        }
        "clip" | "clip-path" | "transform" | "filter" | "mask" => !matches!(value, "none" | "auto"),
        "unicode-bidi" => value.contains("override"),
        "content" => !matches!(value, "none" | "normal"),
        "-webkit-text-fill-color" => true,
        _ => false,
    }
}

/// Whether a style sheet in an element [`restyles`] text.
fn is_restyled(element: &Element) -> bool {
    if element.name == "style" {
        return restyles(&content(element));
    }
    element.children.iter().any(|child| match child {
        Node::Element(inner) => is_restyled(inner),
        Node::Text(_) => false,
    })
}

/// Whether a style sheet may hide, strike out or highlight some of the text.
/// Which text its rules are for isn't looked at.
fn restyles(sheet: &str) -> bool {
    let mut css = String::with_capacity(sheet.len());
    let mut rest = sheet;
    while let Some((before, comment)) = rest.split_once("/*") {
        css.push_str(before);
        rest = comment.split_once("*/").map_or("", |(_, after)| after);
    }
    css.push_str(rest);
    css.split('}').any(|rule| {
        let Some((selector, style)) = rule.rsplit_once('{') else {
            return false;
        };
        let selector = selector.rsplit(['{', ';']).next().unwrap_or_default();
        let page = selector
            .trim_start()
            .trim_start_matches("<!--")
            .split(',')
            .all(|name| matches!(name.trim().to_ascii_lowercase().as_str(), "html" | "body"));
        let mut marks = Marks::default();
        marks.style(style, page);
        marks.hidden || marks.struck || marks.background.is_some() || marks.are_unreadable()
    })
}

/// The line that programs write above a quote, with the date and the name or
/// address of whom they quote.
fn is_attribution(line: &str) -> bool {
    let numbers = line
        .split(|c: char| !c.is_numeric())
        .filter(|number| !number.is_empty())
        .count();
    line.len() < 400 && line.ends_with([':', '：']) && (numbers >= 3 || line.contains('@'))
}

/// Characters that nobody sees or types: the soft hyphen, zero-width ones,
/// the marks that keep a direction, and the byte order mark. Those that turn
/// the text after them around are kept, as they change what is read.
fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{2064}' | '\u{feff}'
        )
}

/// Some servers put "x_" before the classes and ids of what is quoted.
fn unprefixed(mut name: &str) -> &str {
    while let Some(rest) = name.strip_prefix("x_") {
        name = rest;
    }
    name
}

/// Elements whose text no message shows.
pub fn is_hidden(name: &str) -> bool {
    matches!(name, "head" | "style" | "script" | "title" | "template")
}

/// Whether an element with these classes shows a message that came as a file.
pub fn is_embedded(classes: Option<&str>) -> bool {
    classes.is_some_and(|classes| {
        classes
            .split_ascii_whitespace()
            .any(|class| class == EMBEDDED_CLASS)
    })
}

/// Elements that stand in a line of text.
pub fn is_inline(name: &str) -> bool {
    matches!(
        name,
        "a" | "abbr"
            | "b"
            | "big"
            | "cite"
            | "code"
            | "del"
            | "em"
            | "font"
            | "i"
            | "img"
            | "ins"
            | "label"
            | "mark"
            | "q"
            | "s"
            | "small"
            | "span"
            | "strike"
            | "strong"
            | "sub"
            | "sup"
            | "time"
            | "tt"
            | "u"
    )
}

/// Elements that show something other than their text.
fn is_picture(name: &str) -> bool {
    matches!(
        name,
        "img"
            | "picture"
            | "svg"
            | "video"
            | "audio"
            | "canvas"
            | "object"
            | "embed"
            | "iframe"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "meter"
            | "progress"
    )
}

/// The line some programs draw above the header of what they quote.
fn top_border(style: &str) -> bool {
    style
        .split(';')
        .filter_map(|declaration| declaration.split_once(':'))
        .any(|(property, value)| {
            property.trim().eq_ignore_ascii_case("border-top")
                && value.to_ascii_lowercase().contains("solid")
        })
}

/// The background that a value sets: none for white, which marks nothing. A
/// value that lets the one below through sets none at all.
fn background(value: &str) -> Option<Option<Arc<str>>> {
    let value = value.to_ascii_lowercase().replace(", ", ",");
    let words: Vec<&str> = value
        .split_whitespace()
        .filter(|word| {
            !matches!(
                *word,
                "none"
                    | "transparent"
                    | "rgba(0,0,0,0)"
                    | "initial"
                    | "inherit"
                    | "unset"
                    | "auto"
                    | "repeat"
                    | "scroll"
                    | "0%"
                    | "0px"
                    | "0"
                    | "padding-box"
                    | "border-box"
                    | "!important"
            )
        })
        .collect();
    match words[..] {
        [] => None,
        ["white" | "#fff" | "#ffffff" | "rgb(255,255,255)"] => Some(None),
        _ => Some(Some(Arc::from(words.join(" ")))),
    }
}

enum Color {
    /// That of the text around.
    Same,
    Is(Rgb),
    Unknown,
}

fn color(value: &str) -> Color {
    let value = value.trim().to_ascii_lowercase();
    let hex = |digits: &str| -> Option<Rgb> {
        let digits: Vec<u8> = digits
            .chars()
            .map(|c| c.to_digit(16).map(|digit| digit as u8))
            .collect::<Option<_>>()?;
        match digits[..] {
            [r, g, b] => Some([r * 17, g * 17, b * 17]),
            [r, s, g, h, b, c] => Some([r * 16 + s, g * 16 + h, b * 16 + c]),
            _ => None,
        }
    };
    let parts = |parts: &str| -> Option<Rgb> {
        let parts = parts.strip_suffix(')')?;
        let parts: Vec<f32> = parts
            .split([',', ' ', '/'])
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        match parts[..] {
            [r, g, b] => Some([r as u8, g as u8, b as u8]),
            [r, g, b, opacity] if opacity >= 0.5 => Some([r as u8, g as u8, b as u8]),
            _ => None,
        }
    };
    let known = match value.as_str() {
        "inherit" | "currentcolor" | "unset" => return Color::Same,
        "black" | "windowtext" | "initial" => Some([0, 0, 0]),
        "white" => Some([255, 255, 255]),
        "gray" | "grey" => Some([128, 128, 128]),
        "silver" => Some([192, 192, 192]),
        "red" => Some([255, 0, 0]),
        "maroon" | "darkred" => Some([128, 0, 0]),
        "orange" => Some([255, 165, 0]),
        "yellow" => Some([255, 255, 0]),
        "olive" => Some([128, 128, 0]),
        "green" => Some([0, 128, 0]),
        "lime" => Some([0, 255, 0]),
        "teal" => Some([0, 128, 128]),
        "aqua" | "cyan" => Some([0, 255, 255]),
        "blue" => Some([0, 0, 255]),
        "navy" | "darkblue" => Some([0, 0, 128]),
        "purple" => Some([128, 0, 128]),
        "fuchsia" | "magenta" => Some([255, 0, 255]),
        value => match value.strip_prefix('#') {
            Some(digits) => hex(digits),
            None => value
                .strip_prefix("rgb(")
                .or_else(|| value.strip_prefix("rgba("))
                .and_then(parts),
        },
    };
    known.map_or(Color::Unknown, Color::Is)
}

/// Where a link leads, unless its own text says so, as when a program makes
/// links of the addresses in a text.
fn link(address: &str, text: &str) -> Option<Arc<str>> {
    fn bare(address: &str) -> &str {
        let address = address.trim();
        ["https://", "http://", "mailto:"]
            .into_iter()
            .find_map(|scheme| address.strip_prefix(scheme))
            .unwrap_or(address)
            .trim_end_matches('/')
    }
    (bare(address) != bare(text)).then(|| Arc::from(address.trim()))
}

/// The text in an element, as it is written.
fn content(element: &Element) -> String {
    fn collect(element: &Element, out: &mut String) {
        for child in &element.children {
            match child {
                Node::Text(text) => out.push_str(text),
                Node::Element(inner) => collect(inner, out),
            }
        }
    }
    let mut out = String::new();
    collect(element, &mut out);
    out
}

/// Whether the text right before a quote says that it is a forwarded
/// message. Programs rule off that title, in any language, with ten dashes,
/// or begin a forward with it.
fn names_forward(before: &str) -> bool {
    const NEAR: usize = 1500;
    let mut from = before.len().saturating_sub(NEAR);
    while !before.is_char_boundary(from) {
        from += 1;
    }
    let near = &before[from..];
    near.contains("----------") || near.to_lowercase().contains("forwardedmessage")
}

/// The lengths of the ends of `text` that `earlier` starts with, the longest
/// first, in time linear in both (the prefix function of Knuth, Morris and
/// Pratt).
fn repeated_lengths(text: &str, earlier: &str) -> impl Iterator<Item = usize> + use<> {
    let longest = text.len().min(earlier.len());
    let (text, start) = (
        &text.as_bytes()[text.len() - longest..],
        &earlier.as_bytes()[..longest],
    );
    let mut back = vec![0u32; longest];
    let mut matched = 0;
    for index in 1..longest {
        while matched > 0 && start[index] != start[matched] {
            matched = back[matched - 1] as usize;
        }
        matched += usize::from(start[index] == start[matched]);
        back[index] = matched as u32;
    }
    matched = 0;
    for &byte in text {
        while matched > 0 && (matched == longest || byte != start[matched]) {
            matched = back[matched - 1] as usize;
        }
        matched += usize::from(longest > 0 && byte == start[matched]);
    }
    std::iter::successors(Some(matched), move |&length| {
        length.checked_sub(1).map(|last| back[last] as usize)
    })
    .take_while(|&length| length > 0)
}

/// How a message ends where it repeats an earlier one, as
/// [`ComparedText::as_str`] has it: the end of its HTML, and of its text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepeatedEnd {
    pub html: Option<Arc<str>>,
    pub text: Option<Arc<str>>,
}

/// A stored body.
#[derive(Default)]
struct Body {
    text: Option<String>,
    html: Option<String>,
}

impl Body {
    fn own_html(&self) -> Option<&str> {
        own_html(self.html.as_deref(), self.text.as_deref())
    }
}

/// One version of the message, and where the quote of an earlier message that
/// ends it begins.
struct Version {
    text: ComparedText,
    start: Option<usize>,
}

impl Version {
    fn new(text: ComparedText) -> Self {
        Self { text, start: None }
    }

    fn compare(&mut self, earlier: &ComparedText) {
        if self.start.is_none() && !self.text.restyled && !earlier.restyled {
            let len = self.text.text.len();
            self.start = repeated_lengths(&self.text.text, &earlier.text)
                .find(|&length| self.text.quotes_from(len - length, earlier, length))
                .map(|length| len - length);
        }
    }

    fn end(&self) -> Option<Arc<str>> {
        self.start.map(|start| Arc::from(&self.text.text[start..]))
    }
}

/// The message in the versions that are compared.
struct Shown {
    html: Option<Version>,
    text: Option<Version>,
}

impl Shown {
    fn new(body: &Body) -> Self {
        Self {
            html: body
                .own_html()
                .and_then(ComparedText::of_html)
                .map(Version::new),
            text: body
                .text
                .as_deref()
                .map(|text| Version::new(ComparedText::of_text(text))),
        }
    }

    fn compare(&mut self, earlier: &Body) {
        // As the reader shows it.
        let earlier = match (earlier.own_html(), &earlier.text) {
            (Some(html), _) => ComparedText::of_html(html),
            (None, text) => text.as_deref().map(ComparedText::of_text),
        };
        if let Some(earlier) = earlier {
            for own in [&mut self.html, &mut self.text].into_iter().flatten() {
                own.compare(&earlier);
            }
        }
    }

    /// Whether the quoted message was found, in the HTML where there is one.
    fn is_found(&self) -> bool {
        self.html
            .as_ref()
            .or(self.text.as_ref())
            .is_none_or(|version| version.start.is_some())
    }

    fn end(&self) -> RepeatedEnd {
        let end = |version: &Option<Version>| version.as_ref().and_then(Version::end);
        RepeatedEnd {
            html: end(&self.html),
            text: end(&self.text),
        }
    }
}

/// Whether something in a body could mark a quote. Most mail holds nothing
/// of the kind, and costs no more than this.
fn may_quote(text: Option<&str>, html: Option<&str>) -> bool {
    const SIGNS: [&str; 9] = [
        "<blockquote",
        "flectar-quote",
        "gmail_quote",
        "yahoo_quoted",
        "divRplyFwdMsg",
        "appendonsend",
        "OLK_SRC_BODY_SECTION",
        "mail-editor-reference-message",
        "border-top",
    ];
    html.is_some_and(|html| SIGNS.iter().any(|sign| html.contains(sign)))
        || text.is_some_and(|text| text.starts_with('>') || text.contains("\n>"))
}

/// Who an earlier message is from and who got it.
struct Earlier {
    id: i64,
    bytes: usize,
    from: String,
    from_list: bool,
    reply_to: HashSet<String>,
    recipients: HashSet<String>,
}

impl Earlier {
    /// The address of a person who wrote it. Some mailing lists put their own
    /// there, to which the message went as well.
    fn author(&self) -> Option<&str> {
        (!(self.from_list && self.recipients.contains(&self.from))).then_some(&self.from)
    }

    /// Whether a message to `recipients` goes on with this one rather than
    /// showing it to someone else: it goes to its author, to where the author
    /// wants answers, or to someone who got it and has written in the
    /// conversation. Anything else can be the address of a group, to which
    /// people also forward what some of it have, or one's own.
    fn is_answered_by(
        &self,
        recipients: &HashSet<String>,
        writers: &HashSet<String>,
        own: &OwnAddresses,
    ) -> bool {
        self.author().is_some_and(|from| recipients.contains(from))
            || self
                .reply_to
                .difference(&self.recipients)
                .any(|to| recipients.contains(to))
            || self
                .recipients
                .iter()
                .any(|to| recipients.contains(to) && writers.contains(to) && !own.contains(to))
    }
}

fn lower(email: &str) -> String {
    email.trim().to_lowercase()
}

/// The earlier messages of the conversation that `recipients` may be sent the
/// quote of, the newest first, and no more than may be read. It reads how
/// long their bodies are, and not the bodies.
fn earlier_messages(
    conn: &Connection,
    thread_id: i64,
    date: i64,
    recipients: &HashSet<String>,
) -> Result<Vec<i64>> {
    let addresses = |json: Option<String>| -> HashSet<String> {
        json.and_then(|json| serde_json::from_str::<Vec<Address>>(&json).ok())
            .unwrap_or_default()
            .iter()
            .map(|address| lower(&address.email))
            .collect()
    };
    let mut statement = conn.prepare_cached(
        "SELECT m.id, m.from_addr, m.reply_to, m.to_json, m.cc_json,
                m.list_unsubscribe IS NOT NULL,
                COALESCE(octet_length(b.html_body), 0) + COALESCE(octet_length(b.text_body), 0)
         FROM messages m JOIN message_bodies b ON b.message_id = m.id
         WHERE m.thread_id = ?1 AND m.date < ?2 AND m.is_draft = 0 AND m.body_state = 'cached'
           AND NOT EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'spam')
           AND NOT EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                           WHERE mf.message_id = m.id AND f.role = 'spam')
         ORDER BY m.date DESC, m.id DESC LIMIT ?3",
    )?;
    let earlier = statement
        .query_map(params![thread_id, date, EARLIER_MESSAGES], |row| {
            let mut to = addresses(row.get(3)?);
            to.extend(addresses(row.get(4)?));
            Ok(Earlier {
                id: row.get(0)?,
                from: lower(&row.get::<_, Option<String>>(1)?.unwrap_or_default()),
                reply_to: addresses(row.get(2)?),
                recipients: to,
                from_list: row.get(5)?,
                bytes: usize::try_from(row.get::<_, i64>(6)?).unwrap_or(usize::MAX),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if earlier.is_empty() {
        return Ok(Vec::new());
    }
    let writers: HashSet<String> = earlier
        .iter()
        .filter_map(|message| message.author().map(str::to_owned))
        .collect();
    let own = repo::sender_identities::own_addresses_of_all(conn)?;
    let mut left = MOST_BYTES;
    Ok(earlier
        .iter()
        .filter(|message| message.is_answered_by(recipients, &writers, &own))
        .filter(|message| {
            let fits = message.bytes <= left;
            left -= if fits { message.bytes } else { 0 };
            fits
        })
        .take(EARLIER_BODIES)
        .map(|message| message.id)
        .collect())
}

fn stored_body(conn: &Connection, message_id: i64) -> Result<Option<Body>> {
    Ok(conn
        .prepare_cached("SELECT text_body, html_body FROM message_bodies WHERE message_id = ?1")?
        .query_row([message_id], |row| {
            Ok(Body {
                text: row.get(0)?,
                html: row.get(1)?,
            })
        })
        .optional()?)
}

/// A message whose end may repeat an earlier one, from
/// [`ReplyBody::of`].
pub struct ReplyBody {
    thread_id: i64,
    date: i64,
    recipients: HashSet<String>,
    body: Body,
}

impl ReplyBody {
    /// `message`, unless it quotes nothing, forwards a message, or is too
    /// long to be compared while it opens.
    pub fn of(message: &MessageDetail) -> Option<Self> {
        let within = |body: &Option<String>| {
            body.as_ref()
                .filter(|body| body.len() <= MOST_BYTES)
                .cloned()
        };
        let body = Body {
            text: within(&message.text_body),
            html: within(&message.html_body),
        };
        let quotes = !message.is_draft
            && message.body_state == "cached"
            && !is_forward_subject(&message.subject)
            && may_quote(body.text.as_deref(), body.html.as_deref());
        quotes.then(|| Self {
            thread_id: message.thread_id,
            date: message.date,
            recipients: message
                .to
                .iter()
                .chain(&message.cc)
                .map(|address| lower(&address.email))
                .collect(),
            body,
        })
    }
}

impl Core {
    /// How a message ends where it repeats an earlier message of its
    /// conversation that is stored on this device. It reads one body after
    /// the other until it finds the quoted one, so nothing else that asks the
    /// database waits long.
    pub async fn repeated_end(&self, reply: ReplyBody) -> RepeatedEnd {
        let started = Instant::now();
        let ReplyBody {
            thread_id,
            date,
            recipients,
            body,
        } = reply;
        let earlier = self
            .db
            .read(move |conn| earlier_messages(conn, thread_id, date, &recipients))
            .await
            .unwrap_or_default();
        if earlier.is_empty() {
            return RepeatedEnd::default();
        }
        let Ok(mut shown) = tokio::task::spawn_blocking(move || Shown::new(&body)).await else {
            return RepeatedEnd::default();
        };
        for (compared, id) in earlier.into_iter().enumerate() {
            if compared > 0 && started.elapsed() > LONGEST_SEARCH {
                break;
            }
            let Ok(Some(earlier)) = self.db.read(move |conn| stored_body(conn, id)).await else {
                continue;
            };
            // The database has one reader, which needn't wait for this.
            let compared = tokio::task::spawn_blocking(move || {
                shown.compare(&earlier);
                shown
            });
            match compared.await {
                Ok(compared) => shown = compared,
                Err(_) => return RepeatedEnd::default(),
            }
            if shown.is_found() {
                break;
            }
        }
        shown.end()
    }
}

#[cfg(test)]
#[path = "repeated_text_tests.rs"]
mod tests;
