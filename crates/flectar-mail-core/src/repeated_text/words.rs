//! The words of a message in the form in which a message and its quote have
//! the same. They say which messages are worth comparing, and nothing more:
//! how the words look, what hides them and the order of columns and lists
//! aren't in them. Never fold a quote because its words are the same. The app
//! compares what its engine makes of both messages first (`renderer/quotes/`).

use super::same::address;
use std::ops::Range;

/// The class of a message shown inside another's body
/// ([`crate::mime::with_messages`]). It came as a file, so it is no quote.
pub const EMBEDDED_CLASS: &str = "flectar-embedded-message";

/// Stands for a picture among the words.
pub(super) const PICTURE: char = '\u{fffc}';

/// Elements whose text no message shows.
pub fn is_hidden(name: &str) -> bool {
    matches!(
        name,
        "head" | "meta" | "style" | "script" | "title" | "template"
    )
}

/// Elements that stand in a line of text.
pub fn is_inline(name: &str) -> bool {
    matches!(
        name,
        "a" | "abbr"
            | "acronym"
            | "area"
            | "b"
            | "bdi"
            | "bdo"
            | "big"
            | "cite"
            | "code"
            | "data"
            | "del"
            | "dfn"
            | "em"
            | "font"
            | "i"
            | "img"
            | "ins"
            | "kbd"
            | "label"
            | "map"
            | "mark"
            | "nobr"
            | "q"
            | "rb"
            | "rp"
            | "rt"
            | "rtc"
            | "ruby"
            | "s"
            | "samp"
            | "small"
            | "span"
            | "strike"
            | "strong"
            | "sub"
            | "sup"
            | "time"
            | "tt"
            | "u"
            | "var"
            | "wbr"
    )
}

/// Elements that begin a line of their own and do nothing else to their text
/// that isn't read elsewhere.
pub fn is_block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "br"
            | "caption"
            | "center"
            | "col"
            | "colgroup"
            | "dd"
            | "details"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "figcaption"
            | "figure"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "html"
            | "li"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

/// Elements that show something other than their text.
pub fn is_picture(name: &str) -> bool {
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

/// White space between two characters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    #[default]
    None,
    Blank,
    /// With a line break as the HTML is written, which shows as a space.
    Break,
    /// The edge of a line or a cell that shows, or a space that stays one.
    Edge,
}

/// An element that [`ComparedText::open`] opened, to close it with.
pub struct Opened {
    line: bool,
    quote: bool,
    clear: bool,
    /// A line stands at its left, as beside a quote.
    beside: bool,
    header: bool,
    forward: Option<usize>,
    /// The number of a link.
    link: Option<usize>,
    /// The look of the text around it.
    around: Look,
}

/// The color of text and the one behind it, where they aren't black, white or
/// gray.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Look {
    color: Option<u32>,
    behind: Option<u32>,
}

impl Look {
    /// What an element makes of it.
    fn within(mut self, name: &str, style: &str, color: Option<&str>) -> Self {
        if let Some(color) = color.and_then(own_color) {
            self.color = color;
        }
        if name == "mark" {
            self.behind = Some(u32::MAX);
        }
        for (property, value) in declarations(style) {
            let of = match property.to_ascii_lowercase().as_str() {
                "color" => &mut self.color,
                "background" | "background-color" => &mut self.behind,
                _ => continue,
            };
            if let Some(color) = own_color(value) {
                *of = color;
            }
        }
        self
    }
}

/// The words of a message, and where its quotes begin. Any white space is one
/// space, and so are the edges of blocks, lines and cells, as mail programs
/// set lines anew. Characters nobody sees are left out. Typographic quotation
/// marks, dashes and ellipses are read as the plain ones some programs turn
/// them into. All else is kept.
///
/// The core reads stored HTML into it and the reader its document, element by
/// element, so that both find the same place.
#[derive(Clone, Debug, Default)]
pub struct ComparedText {
    pub(super) text: String,
    last: Option<char>,
    line_start: bool,
    gap: Gap,
    pub(super) quotes: usize,
    /// A quote opened, and has no text yet.
    quote_opened: bool,
    /// Where the first line of the quote begins, while it is read.
    first_line: Option<usize>,
    /// Where the line begins that is read.
    line_from: usize,
    /// How many lines of a header came one after the other, since a title or
    /// the edge of a block that can hold a quote.
    header_lines: Option<usize>,
    /// The open blocks with a line at their left, and whether each is a quote.
    beside: Vec<bool>,
    /// One opened, and has no text yet.
    beside_opened: bool,
    /// How many of the open quotes have marks that programs put around nothing
    /// but the message quoted.
    clear: usize,
    /// Where the first text in such a mark begins, and whether more stands
    /// below the mark.
    clear_from: Option<usize>,
    clear_goes_on: bool,
    /// It has the mark of a program in which people often answer within what
    /// they quote.
    can_hold_answers: bool,
    /// Where quotes begin, and where lines end.
    quote_starts: Vec<usize>,
    pub(super) line_ends: Vec<usize>,
    /// Where the lines of plain text begin as they are written.
    pub(super) written_lines: Vec<usize>,
    written_line: bool,
    /// A header that some programs put before what they quote was read.
    after_header: bool,
    /// Where the last character that no quote holds ends.
    unquoted_end: usize,
    /// Where each forward's own element begins and ends.
    forwards: Vec<(usize, usize)>,
    /// Where each picture is, the address it is loaded from, and the words
    /// that stand for it.
    pictures: Vec<(usize, Box<str>, Box<str>)>,
    look: Look,
    /// How many links are open. Their words have a color of their own.
    linked: usize,
    /// The looks of the words in quotes, and where each begins.
    looks: Vec<(usize, Look)>,
    /// Where its links stand, and where they lead.
    pub(super) links: Vec<(Range<usize>, Box<str>)>,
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
                self.gap = self.gap.max(match c {
                    '\n' => Gap::Break,
                    ' ' | '\t' | '\r' | '\u{c}' => Gap::Blank,
                    _ => Gap::Edge,
                });
            } else if !invisible(c) {
                let at = self.push(c);
                first.get_or_insert(at);
                let counts = self.quotes > 0 && self.linked == 0 && c.is_alphanumeric();
                if counts && self.looks.last().is_none_or(|&(_, last)| last != self.look) {
                    self.looks.push((at, self.look));
                }
            }
        }
        first
    }

    /// A line or a cell begins or ends here.
    pub fn end_line(&mut self) {
        self.line_start = true;
        self.gap = Gap::Edge;
    }

    /// A line of plain text whose quote marks say how deep it is quoted. Its
    /// lines can be broken anywhere, so only an empty one, or one of another
    /// depth, ends the one before.
    pub(super) fn push_line(&mut self, depth: usize, line: &str) {
        let blank = line.trim().is_empty();
        self.line_start |= blank || depth != self.quotes;
        self.gap = Gap::Edge;
        if blank && depth == 0 {
            return;
        }
        if depth != self.quotes {
            self.quote_opened = depth > self.quotes;
            self.quotes = depth;
            self.clear = depth;
        }
        self.written_line = true;
        self.push_text(line);
    }

    /// Goes on with `c`, as programs may write it.
    fn push(&mut self, c: char) -> usize {
        let mut buffer = [0; 4];
        let written = match c {
            // The low ones look like commas.
            '\u{2018}' | '\u{2019}' | '\u{201b}' => "'",
            '\u{201c}' | '\u{201d}' | '\u{201f}' => "\"",
            '\u{2010}'..='\u{2015}' => "-",
            '…' => "...",
            c => c.encode_utf8(&mut buffer),
        };
        let before = self.text.len();
        let mut begins = std::mem::take(&mut self.quote_opened);
        let opened = begins;
        if self.line_start {
            if self.last.is_some() {
                self.line_ends.push(before);
            }
            if let Some(first) = self.first_line.take() {
                begins |= is_attribution(&self.text[first..]);
            }
            begins |= self.ends_header();
        }
        let beside_opened = std::mem::take(&mut self.beside_opened);
        if beside_opened {
            self.header_lines = Some(0);
        }
        if let Some(last) = self.last
            && self.gap != Gap::None
            && !(self.gap == Gap::Break && is_wide(last) && is_wide(c))
        {
            self.text.push(' ');
        }
        let at = self.text.len();
        if begins {
            self.quote_starts.push(at);
        }
        if opened {
            self.first_line = Some(at);
        }
        if self.line_start {
            self.line_from = at;
        }
        if self.clear > 0 {
            self.clear_from.get_or_insert(at);
        } else {
            self.clear_goes_on |= self.clear_from.is_some();
        }
        if std::mem::take(&mut self.written_line) {
            self.written_lines.push(at);
        }
        self.text.push_str(written);
        self.last = Some(c);
        self.line_start = false;
        self.gap = Gap::None;
        if self.quotes == 0 && !self.after_header {
            self.unquoted_end = self.text.len();
        }
        at
    }

    /// A line ends. Whether it was the last one so far of a header that says
    /// whom the text below is from: three lines or more such as "From: Ana",
    /// in any language, below a title ruled off or at the top of a block with
    /// a line at its left.
    fn ends_header(&mut self) -> bool {
        let line = &self.text[self.line_from..];
        if is_title(line) {
            self.header_lines = Some(0);
            return false;
        }
        self.header_lines = self
            .header_lines
            .filter(|_| is_header_line(line))
            .map(|lines| lines + 1);
        if self.header_lines.is_none_or(|lines| lines < 3) {
            return false;
        }
        match self.beside.last_mut() {
            Some(quote) if !*quote => {
                *quote = true;
                self.quotes += 1;
            }
            Some(_) => {}
            None => self.after_header |= self.quotes == 0,
        }
        true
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
        let can_hold_answers = matches!(
            id,
            "OLK_SRC_BODY_SECTION" | "mail-editor-reference-message-container"
        );
        self.can_hold_answers |= can_hold_answers;
        let clear = name == "blockquote" || has_class(&["yahoo_quoted"]) || can_hold_answers;
        let opened = Opened {
            line: !is_inline(name),
            clear,
            quote: clear || has_class(&["flectar-quote", "gmail_quote", "gmail_quote_container"]),
            header: matches!(id, "divRplyFwdMsg" | "appendonsend")
                || (has_line(style, "border-top") && content().matches([':', '：']).count() >= 3),
            beside: name != "blockquote" && has_line(style, "border-left"),
            forward: has_class(&["flectar-forward", "moz-forward-container"])
                .then_some(self.text.len()),
            link: attribute("href").map(|link| {
                let at = self.text.len();
                self.links.push((at..at, address(link).into_owned().into()));
                self.links.len() - 1
            }),
            around: self.look,
        };
        self.linked += usize::from(opened.link.is_some());
        self.look = self
            .look
            .within(name, style, attribute("color").filter(|_| name == "font"));
        if opened.line {
            self.end_line();
        }
        self.quotes += usize::from(opened.quote);
        self.quote_opened |= opened.quote;
        self.clear += usize::from(opened.clear);
        if opened.beside {
            self.beside.push(false);
            self.beside_opened = true;
        }
        let picture = is_picture(name).then(|| {
            let at = self.push(PICTURE);
            let [source, words] = ["src", "alt"].map(|name| attribute(name).unwrap_or_default());
            let source = if name == "img" { source } else { "" };
            self.pictures.push((at, source.into(), words.trim().into()));
            at
        });
        (opened, picture)
    }

    pub fn close(&mut self, opened: Opened) {
        self.linked -= usize::from(opened.link.is_some());
        self.look = opened.around;
        if opened.line {
            self.end_line();
        }
        if opened.quote {
            self.quotes -= 1;
            self.clear -= usize::from(opened.clear);
            self.quote_opened = false;
            self.first_line = None;
        }
        if opened.beside {
            let quote = usize::from(self.beside.pop().unwrap_or_default());
            self.quotes -= quote;
            self.beside_opened = false;
            self.header_lines = None;
        }
        if opened.header {
            self.after_header = true;
            self.quote_opened = true;
        }
        if let Some(start) = opened.forward {
            self.forwards.push((start, self.text.len()));
        }
        if let Some((place, _)) = opened.link.and_then(|link| self.links.get_mut(link)) {
            place.end = self.text.len();
        }
    }

    /// Which of the pictures stands there.
    pub(super) fn picture_at(&self, place: usize) -> usize {
        self.pictures.partition_point(|&(at, ..)| at < place)
    }

    /// Where a picture is loaded from, and the words that stand for it.
    /// Nothing where it isn't known.
    pub(super) fn picture(&self, index: usize) -> (&str, &str) {
        self.pictures
            .get(index)
            .map_or(("", ""), |(_, source, words)| (source, words))
    }

    /// Whether words from `start` on have a color or a marking of their own,
    /// as people set off what they write in a quote. Links don't count.
    pub(super) fn has_marked_words(&self, start: usize) -> bool {
        let first = self.looks.partition_point(|&(at, _)| at <= start);
        let mut looks = self.looks[first.saturating_sub(1)..].iter();
        let first = looks.next().map(|&(_, look)| look);
        looks.any(|&(_, look)| Some(look) != first)
    }

    /// Whether the line at `place` is one that programs put above a message:
    /// a title, the line that says whom it is from, or a line of a header.
    pub(super) fn is_above_message(&self, place: usize) -> bool {
        /// So many lines are a header, as in [`Self::ends_header`].
        const LINES: usize = 3;
        let line = |starts: &[usize], index: usize| {
            let from = index.checked_sub(1).map_or(0, |before| starts[before]);
            let to = starts.get(index).copied().unwrap_or(self.text.len());
            self.text[from..to].trim()
        };
        let number = |starts: &[usize]| starts.partition_point(|&start| start <= place);
        // The line that names the writer can be broken.
        if is_attribution(line(&self.line_ends, number(&self.line_ends))) {
            return true;
        }
        let starts = if self.written_lines.is_empty() {
            &self.line_ends
        } else {
            &self.written_lines
        };
        let index = number(starts);
        let is_header = |index: &usize| is_header_line(line(starts, *index));
        let above = (0..=index).rev().take(LINES).take_while(is_header);
        let below = (index + 1..=starts.len()).take(LINES).take_while(is_header);
        let own = line(starts, index);
        is_title(own)
            || is_attribution(own)
            || is_header_line(own) && above.count() + below.count() >= LINES
    }

    /// The places from which on all of the message is one quote. A forward
    /// isn't a quote.
    pub(super) fn quotes(&self) -> impl Iterator<Item = usize> + '_ {
        let starts = self.quote_starts.iter().copied();
        starts.filter(|&start| self.is_quote(start))
    }

    /// The place from which on all of the message is a quote, and nobody wrote
    /// anything beside it: a mark holds it that programs put around nothing
    /// else, and no other text stands between two of them or below.
    pub(super) fn clear_quote(&self) -> Option<usize> {
        self.clear_from
            .filter(|&start| !self.clear_goes_on && self.is_quote(start))
    }

    /// The lines from `start` on.
    fn lines_from(&self, start: usize) -> impl Iterator<Item = &str> {
        let ends = self.line_ends.iter().copied();
        let ends = ends.filter(move |&end| end > start);
        ends.chain([self.text.len()]).scan(start, |from, end| {
            let line = self.text[*from..end].trim();
            *from = end;
            Some(line)
        })
    }

    /// Whether the line right above the quote at `start`, or its first one,
    /// says whom it is from, as programs write it above an answer.
    pub(super) fn has_attribution(&self, start: usize) -> bool {
        self.line_above(start).1.ends_with([':', '：'])
            || self.lines_from(start).next().is_some_and(is_attribution)
    }

    /// The line right above the quote at `start`, and what stands above that.
    fn line_above(&self, start: usize) -> (&str, &str) {
        let above = self.text[..start].trim_end();
        let from = self.line_ends.iter().rev().find(|&&end| end < above.len());
        let (above, line) = above.split_at(from.copied().unwrap_or_default());
        (above, line.trim())
    }

    /// Whether the quote at `start` can hold the answer to it. People who write
    /// nothing above a quote answer in it, and the message is needed to tell
    /// what they wrote.
    pub(super) fn can_hold_answers(&self, start: usize) -> bool {
        let (above, line) = self.line_above(start);
        let says = |text: &str| text.contains(char::is_alphanumeric);
        self.can_hold_answers || !says(above) && (!says(line) || line.ends_with([':', '：']))
    }

    /// Whether the quote at `start` begins with a header, as answers have it
    /// and forwards, too.
    pub(super) fn begins_with_header(&self, start: usize) -> bool {
        let mut lines = self.lines_from(start).filter(|line| !is_title(line));
        (0..3).all(|_| lines.next().is_some_and(is_header_line))
    }

    fn is_quote(&self, start: usize) -> bool {
        start >= self.unquoted_end
            && !self
                .forwards
                .iter()
                .any(|&(from, to)| from <= start && start < to)
            && !names_forward(&self.text[..start])
    }
}

/// The line that programs write above a quote, with the date and the name or
/// address of whom they quote.
fn is_attribution(line: &str) -> bool {
    let numbers = || {
        line.split(|c: char| !c.is_numeric())
            .filter(|number| !number.is_empty())
            .count()
    };
    line.len() < 500 && line.ends_with([':', '：']) && (line.contains('@') || numbers() >= 3)
}

/// Characters that nobody sees or types: the soft hyphen, places to break or
/// not to break a line, and the byte order mark. Those that set or turn the
/// direction of the text around them, or join letters, are kept, as they
/// change what is read.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}' | '\u{200b}' | '\u{2060}'..='\u{2064}' | '\u{feff}'
    )
}

/// Chinese and Japanese letters and signs, between which a line break in the
/// HTML is no space (CSS Text Level 3, 4.1.3).
fn is_wide(c: char) -> bool {
    matches!(
        c,
        '\u{2e80}'..='\u{312f}'
            | '\u{3190}'..='\u{31ff}'
            | '\u{3220}'..='\u{325f}'
            | '\u{3280}'..='\u{a4cf}'
            | '\u{f900}'..='\u{faff}'
            | '\u{fe30}'..='\u{fe6f}'
            | '\u{ff01}'..='\u{ff60}'
            | '\u{ffe0}'..='\u{ffe6}'
            | '\u{20000}'..='\u{3fffd}'
    )
}

/// Some servers put "x_" before the classes and ids of what is quoted.
fn unprefixed(mut name: &str) -> &str {
    while let Some(rest) = name.strip_prefix("x_") {
        name = rest;
    }
    name
}

/// Whether an element with these classes shows a message that came as a file.
pub fn is_embedded(classes: Option<&str>) -> bool {
    classes.is_some_and(|classes| {
        classes
            .split_ascii_whitespace()
            .any(|class| class == EMBEDDED_CLASS)
    })
}

/// The title that some programs put above the header of what they quote, such
/// as "---- Original message ----".
fn is_title(line: &str) -> bool {
    let title = line.trim_matches('-');
    line.len() < 200
        && line.starts_with("----")
        && line.ends_with("----")
        && title.contains(char::is_alphabetic)
}

/// A line of the header of what is quoted, in any language: a short name, a
/// colon and the value.
fn is_header_line(line: &str) -> bool {
    line.split_once([':', '：']).is_some_and(|(name, _)| {
        let name = name.trim();
        !name.is_empty() && name.chars().count() <= 20 && name.split(' ').count() <= 2
    })
}

/// The line some programs draw above the header of what they quote, or beside
/// all of it.
fn has_line(style: &str, side: &str) -> bool {
    declarations(style).any(|(property, value)| {
        property.eq_ignore_ascii_case(side) && value.to_ascii_lowercase().contains("solid")
    })
}

fn declarations(style: &str) -> impl Iterator<Item = (&str, &str)> {
    style
        .split(';')
        .filter_map(|declaration| declaration.split_once(':'))
        .map(|(property, value)| (property.trim(), value.trim()))
}

/// The color that `value` sets, and none for black, white and gray. Nothing
/// where it sets no color.
fn own_color(value: &str) -> Option<Option<u32>> {
    const MOST_GRAY: u8 = 24;
    let value = value.to_ascii_lowercase();
    let value = value.trim_end_matches("!important").trim();
    let parts = if let Some(hex) = value.strip_prefix('#') {
        let digit = |at: usize| u8::from_str_radix(hex.get(at..=at)?, 16).ok();
        let pair = |at: usize| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok();
        match hex.len() {
            3 | 4 => [0, 1, 2].map(|at| digit(at).map(|digit| digit * 17)),
            _ => [0, 2, 4].map(pair),
        }
    } else if let Some((name, parts)) = value.split_once('(') {
        if !name.starts_with("rgb") {
            return None;
        }
        let mut parts = parts
            .split([',', ' ', '/', ')'])
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().ok());
        [(); 3].map(|()| parts.next().flatten())
    } else {
        return match value {
            "inherit" | "" => None,
            "black" | "white" | "gray" | "grey" | "silver" | "dimgray" | "darkgray"
            | "lightgray" | "gainsboro" | "whitesmoke" | "windowtext" | "window" | "initial"
            | "unset" | "auto" | "none" | "transparent" | "currentcolor" => Some(None),
            name => {
                let number = name.bytes().fold(0_u32, |number, byte| {
                    number.wrapping_mul(31).wrapping_add(byte.into())
                });
                Some(Some(number | 1 << 31))
            }
        };
    };
    let [Some(red), Some(green), Some(blue)] = parts else {
        return None;
    };
    let (least, most) = (red.min(green).min(blue), red.max(green).max(blue));
    let number = u32::from_be_bytes([0, red, green, blue]);
    Some((most - least > MOST_GRAY).then_some(number))
}

/// Whether the text right before a quote says that it is a forwarded
/// message. Programs rule off that title, in any language, with ten dashes,
/// or begin a forward with it. One that names the original message stands
/// above answers, too.
fn names_forward(before: &str) -> bool {
    const NEAR: usize = 1500;
    /// In the languages that a program is known to write it in.
    const ORIGINAL: [&str; 4] = ["original", "ursprüngliche", "oprindelig", "原始"];
    let mut from = before.len().saturating_sub(NEAR);
    while !before.is_char_boundary(from) {
        from += 1;
    }
    let near = &before[from..];
    let mut rest = near;
    while let Some(at) = rest.find("----------") {
        let title = rest[at..].trim_start_matches('-').split_once("----");
        let original = title.filter(|(title, _)| {
            let title = title.to_lowercase();
            title.len() < 100 && ORIGINAL.iter().any(|original| title.contains(original))
        });
        match original {
            Some((_, after)) => rest = after.trim_start_matches('-'),
            None => return true,
        }
    }
    near.to_lowercase().contains("forwarded message")
}
