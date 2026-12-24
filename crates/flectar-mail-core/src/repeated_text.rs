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

mod look;

use look::{
    Color, Effect, Font, Rgb, background, color, declarations, element_effect, is_inherited,
    is_picture, is_table_part, near, property_effect, restyles, size,
};
pub use look::{is_hidden, is_inline, knows_property};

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
/// Begins the number or sign of a list's item, which [`MARKS_END`] ends.
const ITEM: char = '\u{e002}';

/// Text smaller than this, in pixels, can't be read.
const SMALLEST_TEXT: f32 = 5.0;

/// What tells a piece of text from the same words elsewhere.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Marks {
    struck: bool,
    inserted: bool,
    bold: bool,
    underlined: bool,
    /// Above the line, or below it.
    raised: Option<bool>,
    /// None for the usual black.
    color: Option<Rgb>,
    background: Option<Arc<str>>,
    link: Option<Arc<str>>,
    /// In a link, wherever it leads. Programs write its color and its line
    /// into a style sheet or onto the link, so neither counts there.
    in_link: bool,
    direction: Direction,
    /// It may not show, or not as it is written.
    hidden: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Direction {
    #[default]
    LeftToRight,
    RightToLeft,
    /// That of its first letter.
    OfText,
}

/// White space between two characters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    #[default]
    None,
    Blank,
    /// With a line break as the HTML is written, which shows as a space.
    Break,
    /// The edge of a line that shows, or a space that stays one.
    Edge,
}

/// An element that does something to its text that [`Marks`] doesn't tell.
#[derive(Clone, Debug)]
struct Oddity {
    /// Where the text before it, and the text in it, end.
    from: usize,
    to: usize,
    what: Arc<str>,
    hides: bool,
    /// The elements in it do the same, unless they take it back.
    inherited: bool,
}

/// A list whose items are read.
#[derive(Clone, Debug)]
struct List {
    kind: String,
    next: i64,
}

/// Where a quote begins, and where the text before it ends, without what
/// stands between them.
#[derive(Clone, Copy, Debug)]
struct QuoteStart {
    at: usize,
    before: usize,
}

/// An element that [`ComparedText::open`] opened, to close it with.
pub struct Opened {
    marks: Marks,
    line: bool,
    quote: bool,
    header: bool,
    list: bool,
    forward: Option<usize>,
    size: f32,
    only_left_to_right: bool,
    /// Its place among the oddities.
    oddity: Option<usize>,
}

/// The text of a message in the form in which a message and its quote are the
/// same. Any white space is one space, and so are the edges of blocks and
/// lines, as mail programs set lines anew. Characters nobody sees are left
/// out. Typographic quotation marks, dashes and ellipses are read as the
/// plain ones some programs turn them into. All else is kept: cells,
/// pictures, the numbers of lists and how text is marked, too. Programs give
/// a whole quote a color of its own, so a color counts where it changes
/// within one.
///
/// The core reads stored HTML into it and the reader its document, element by
/// element, so that both find the same place.
#[derive(Clone, Debug)]
pub struct ComparedText {
    text: String,
    marks: Marks,
    /// The marks of the last character, and of each stretch of text by where
    /// it begins.
    written: Marks,
    stretches: Vec<(usize, Marks)>,
    /// The color that the quote, or the message, began with.
    base: Rgb,
    /// The color behind the whole message.
    page: Rgb,
    marks_changed: bool,
    last: Option<char>,
    line_start: bool,
    gap: Gap,
    cells: usize,
    quotes: usize,
    /// A quote opened, and has no text yet.
    quote_opened: bool,
    /// Where the first line of the quote begins, while it is read.
    first_line: Option<usize>,
    /// Where quotes begin, and where lines end.
    quote_starts: Vec<QuoteStart>,
    line_ends: Vec<usize>,
    /// A header that some programs put before what they quote was read.
    after_header: bool,
    /// Where the last character that no quote holds ends.
    unquoted_end: usize,
    /// Where each forward's own element begins and ends.
    forwards: Vec<(usize, usize)>,
    /// The first and the last character that may not show.
    hidden: Option<(usize, usize)>,
    oddities: Vec<Oddity>,
    /// How many of those that are open pass on to the elements in them.
    inherited: usize,
    lists: Vec<List>,
    /// The size of the text, in pixels.
    size: f32,
    /// An element around holds no letter that is written right to left.
    only_left_to_right: bool,
    /// A style sheet may change what the text says.
    restyled: bool,
}

impl Default for ComparedText {
    fn default() -> Self {
        Self {
            text: String::new(),
            marks: Marks::default(),
            written: Marks::default(),
            stretches: Vec::new(),
            base: Rgb::default(),
            page: [255; 3],
            marks_changed: false,
            last: None,
            line_start: false,
            gap: Gap::default(),
            cells: 0,
            quotes: 0,
            quote_opened: false,
            first_line: None,
            quote_starts: Vec::new(),
            line_ends: Vec::new(),
            after_header: false,
            unquoted_end: 0,
            forwards: Vec::new(),
            hidden: None,
            oddities: Vec::new(),
            inherited: 0,
            lists: Vec::new(),
            size: 16.0,
            only_left_to_right: false,
            restyled: false,
        }
    }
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
        let mut buffer = [0; 4];
        let written = match c {
            '\u{2018}'..='\u{201b}' => "'",
            '\u{201c}'..='\u{201f}' => "\"",
            '\u{2010}'..='\u{2015}' => "-",
            '…' => "...",
            MARKS | MARKS_END | ITEM => "\u{fffd}",
            c => c.encode_utf8(&mut buffer),
        };
        self.write(c, written)
    }

    /// Goes on with `c`, as it is `written`.
    fn write(&mut self, c: char, written: &str) -> usize {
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
        }
        if let Some(last) = self.last {
            if self.cells > 0 {
                self.text.extend(std::iter::repeat_n('\t', self.cells));
            } else if self.gap != Gap::None
                && !(self.gap == Gap::Break && is_wide(last) && is_wide(c))
            {
                self.text.push(' ');
            }
        }
        if begins || self.marks_changed || self.last.is_none() {
            self.mark(begins);
        }
        let at = self.text.len();
        if begins {
            self.quote_starts.push(QuoteStart { at, before });
        }
        if opened {
            self.first_line = Some(at);
        }
        if self.written.hidden {
            self.hidden = Some((self.hidden.map_or(at, |(first, _)| first), at));
        }
        self.text.push_str(written);
        self.last = Some(c);
        self.line_start = false;
        self.gap = Gap::None;
        self.cells = 0;
        if self.quotes == 0 && !self.after_header {
            self.unquoted_end = self.text.len();
        }
        at
    }

    /// Writes how the next character is marked, if that changes there.
    fn mark(&mut self, begins: bool) {
        let color = match self.marks.in_link {
            true => self.base,
            false => self.marks.color.unwrap_or_default(),
        };
        let recolored = (begins || self.last.is_none()) && color != self.base;
        if recolored {
            self.base = color;
        }
        let marks = Marks {
            color: (color != self.base).then_some(color),
            underlined: self.marks.underlined && !self.marks.in_link,
            in_link: false,
            hidden: self.marks.hidden || self.marks.are_unreadable(self.page),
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
        let mut opened = Opened {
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
            list: matches!(name, "ol" | "ul" | "dir" | "menu"),
            forward: has_class(&["flectar-forward", "moz-forward-container"])
                .then_some(self.text.len()),
            size: self.size,
            only_left_to_right: self.only_left_to_right,
            oddity: None,
        };
        if opened.line {
            self.line_start = true;
            self.gap = Gap::Edge;
        }
        self.cells += usize::from(matches!(name, "td" | "th"));
        self.quotes += usize::from(opened.quote);
        self.quote_opened |= opened.quote;

        let mut found = Found::default();
        let style = declarations(style).unwrap_or_else(|| {
            found.add(Effect::Hides, "style", style);
            Vec::new()
        });
        self.read_element(name, &attribute, &content, &mut found);
        self.read_style(name, &style, &opened.marks, &mut found);
        if name == "a"
            && let Some(address) = attribute("href")
        {
            self.marks.link = link(address, &content());
            self.marks.in_link = true;
        }
        self.marks.hidden |= found.hides || self.size < SMALLEST_TEXT;
        if !found.what.is_empty() {
            // Programs write the same declarations in another order.
            found.what.sort_unstable();
            opened.oddity = Some(self.oddities.len());
            self.inherited += usize::from(found.inherited);
            self.oddities.push(Oddity {
                from: self.text.len(),
                to: usize::MAX,
                what: Arc::from(found.what.join(";")),
                hides: found.hides,
                inherited: found.inherited,
            });
        }
        self.marks_changed |= self.marks != opened.marks;
        let item = self.read_list(name, &attribute, &style);
        let shown = if is_picture(name) {
            Some(self.push(PICTURE))
        } else {
            item.map(|item| {
                let at = self.write(ITEM, &format!("{ITEM}{item}{MARKS_END}"));
                self.gap = Gap::Edge;
                at
            })
        };
        (opened, shown)
    }

    /// What an element and its attributes do to the text in it.
    fn read_element<'a>(
        &mut self,
        name: &str,
        attribute: &impl Fn(&str) -> Option<&'a str>,
        content: &impl Fn() -> String,
        found: &mut Found,
    ) {
        found.add(element_effect(name), "element", name);
        match name {
            "s" | "strike" | "del" => self.marks.struck = true,
            "ins" => {
                self.marks.inserted = true;
                self.marks.underlined = true;
            }
            "u" => self.marks.underlined = true,
            "mark" => self.marks.background = Some(Arc::from("yellow")),
            "b" | "strong" | "th" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.marks.bold = true;
            }
            "sup" => self.marks.raised = Some(true),
            "sub" => self.marks.raised = Some(false),
            _ => {}
        }
        self.size *= match name {
            "sup" | "sub" | "small" | "h5" => 0.83,
            "h6" => 0.67,
            "rt" | "rtc" => 0.5,
            _ => 1.0,
        };
        // A section that is closed.
        if name == "details" && attribute("open").is_none() {
            found.add(Effect::Hides, "details", "");
        }
        if attribute("hidden").is_some() {
            found.add(Effect::Hides, "hidden", "");
        }
        if let Some(face) = attribute("face") {
            let effect = property_effect(name, "font-family", &face.to_ascii_lowercase());
            self.count(found, "font-family", effect, face);
        }
        if name == "font" && attribute("size").is_some() {
            // From 10 pixels up, whatever its value.
            self.size = self.size.max(10.0);
        }
        if is_table_part(name) {
            self.read_table_part(name, attribute, found);
        }
        if let Some(direction) = attribute("dir") {
            self.read_direction(name, direction, content, found);
        }
        for color in ["color", "text"] {
            if let Some(value) = attribute(color)
                && (color == "color" || name == "body")
            {
                self.marks.color(value);
            }
        }
        for name_of_value in ["bgcolor", "background"] {
            if let Some(value) = attribute(name_of_value).and_then(background) {
                self.set_background(name, value);
            }
        }
        if name == "body" {
            for margin in ["leftmargin", "topmargin", "marginwidth", "marginheight"] {
                if let Some(value) = attribute(margin) {
                    let effect = property_effect(name, "margin", value);
                    self.count(found, margin, effect, value);
                }
            }
        }
    }

    /// The attributes that place the cells of a table.
    fn read_table_part<'a>(
        &self,
        name: &str,
        attribute: &impl Fn(&str) -> Option<&'a str>,
        found: &mut Found,
    ) {
        for size_of in ["width", "height"] {
            // The engine leaves out a size of zero there.
            if let Some(value) = attribute(size_of).map(str::trim)
                && !value
                    .trim_end_matches(['%', 'p', 'x'])
                    .trim_matches('0')
                    .is_empty()
            {
                let effect = property_effect(name, size_of, &value.to_ascii_lowercase());
                self.count(found, size_of, effect, value);
            }
        }
        for span in ["colspan", "rowspan"] {
            if let Some(value) = attribute(span).filter(|value| value.trim() != "1") {
                found.add(Effect::Counts, span, value);
            }
        }
        for space in ["border", "cellpadding", "cellspacing"] {
            if let Some(value) = attribute(space) {
                let effect = property_effect(name, "border-spacing", value);
                // A border without a width has one of 1.
                if space != "border" || size(value).is_some() {
                    self.count(found, space, effect, value);
                }
            }
        }
        if name == "table"
            && let Some(value) = attribute("align")
            && ["left", "right"]
                .iter()
                .any(|side| value.trim().eq_ignore_ascii_case(side))
        {
            found.add(Effect::Counts, "float", value);
        }
    }

    fn read_direction(
        &mut self,
        name: &str,
        direction: &str,
        content: &impl Fn() -> String,
        found: &mut Found,
    ) {
        let direction = match direction.to_ascii_lowercase().as_str() {
            "ltr" => Direction::LeftToRight,
            "rtl" => Direction::RightToLeft,
            "auto" => Direction::OfText,
            _ => return,
        };
        if direction != Direction::RightToLeft && self.marks.direction == Direction::LeftToRight {
            // It changes nothing in text that has no other direction.
            self.only_left_to_right =
                self.only_left_to_right || !content().contains(is_right_to_left);
            if self.only_left_to_right {
                return;
            }
        }
        self.marks.direction = direction;
        if is_inline(name) {
            // The text around it is set in order without looking into it.
            found.add(Effect::Counts, "dir", &format!("{direction:?}"));
        }
    }

    /// What an element's `style` sets, over what the element does by itself.
    /// `around` marks the text that the element stands in.
    fn read_style(
        &mut self,
        name: &str,
        style: &[(String, String)],
        around: &Marks,
        found: &mut Found,
    ) {
        for (property, value) in style {
            let value = value.as_str();
            let effect = property_effect(name, property, value);
            self.count(found, property, effect, value);
            match property.as_str() {
                "text-decoration" | "text-decoration-line" => {
                    // The lines of the text around go on through it.
                    self.marks.struck = around.struck || value.contains("line-through");
                    self.marks.underlined = around.underlined || value.contains("underline");
                }
                "font-weight" => {
                    self.marks.bold = match value {
                        "inherit" | "unset" => around.bold,
                        "revert" => self.marks.bold,
                        value => {
                            value.starts_with("bold")
                                || value.parse::<f32>().is_ok_and(|weight| weight >= 600.0)
                        }
                    };
                }
                "font-size" => self.size = look::font_size(value, self.around_size(name)),
                "font" => {
                    let font = Font::read(value);
                    self.marks.bold = font.bold.unwrap_or(around.bold);
                    if let Some(size) = font.size {
                        self.size = look::font_size(size, self.around_size(name));
                    }
                }
                "vertical-align" if !is_table_part(name) => {
                    self.marks.raised = match value {
                        "super" => Some(true),
                        "sub" => Some(false),
                        _ => around.raised,
                    };
                }
                "color" => {
                    self.marks.color = around.color;
                    self.marks.color(value);
                }
                "background" | "background-color" => match background(value) {
                    Some(background) => self.set_background(name, background),
                    None if !is_page(name) => {
                        self.marks.background.clone_from(&around.background);
                    }
                    None => {}
                },
                "background-image" => {
                    if let Some(background) = background(value) {
                        self.set_background(name, background);
                    }
                }
                "direction" => {
                    self.marks.direction = match value {
                        "rtl" => Direction::RightToLeft,
                        "ltr" | "initial" => Direction::LeftToRight,
                        _ => around.direction,
                    };
                    if is_inline(name) && self.marks.direction != around.direction {
                        found.add(Effect::Counts, "dir", value);
                    }
                }
                _ => {}
            }
        }
    }

    /// The size of the text around an element that made its own smaller.
    fn around_size(&self, name: &str) -> f32 {
        match name {
            "sup" | "sub" | "small" | "h5" => self.size / 0.83,
            "h6" => self.size / 0.67,
            _ => self.size,
        }
    }

    /// Notes what a property does. A harmless value counts as well where it
    /// takes back what an element around it does.
    fn count(&self, found: &mut Found, property: &str, effect: Option<Effect>, value: &str) {
        match effect {
            Some(Effect::Harmless) if self.inherited > 0 && is_inherited(property) => {
                found.add(Effect::Counts, property, value);
            }
            Some(effect) => found.add(effect, property, value),
            None => {}
        }
    }

    /// What is behind the whole page marks nothing in it, but its text has to
    /// be readable on it.
    fn set_background(&mut self, name: &str, background: Option<Arc<str>>) {
        if !is_page(name) {
            self.marks.background = background;
            return;
        }
        match background.as_deref().map(color) {
            None => self.page = [255; 3],
            Some(Color::Is(color)) => self.page = color,
            Some(_) => self.marks.hidden = true,
        }
        self.marks_changed = true;
    }

    /// Reads a list or an item of one. Returns the number or the sign that
    /// shows before the item.
    fn read_list<'a>(
        &mut self,
        name: &str,
        attribute: &impl Fn(&str) -> Option<&'a str>,
        style: &[(String, String)],
    ) -> Option<String> {
        let kind = |usual: &str| {
            let mut kind = match attribute("type").map(str::trim) {
                Some("1") => "decimal",
                Some("a") => "lower-alpha",
                Some("A") => "upper-alpha",
                Some("i") => "lower-roman",
                Some("I") => "upper-roman",
                Some(value)
                    if ["disc", "circle", "square"]
                        .iter()
                        .any(|sign| value.eq_ignore_ascii_case(sign)) =>
                {
                    "disc"
                }
                _ => usual,
            }
            .to_owned();
            for (property, value) in style {
                if !matches!(property.as_str(), "list-style" | "list-style-type") {
                    continue;
                }
                let words = || {
                    value
                        .split(' ')
                        .filter(|word| !matches!(*word, "inside" | "outside"))
                };
                let word = words().find(|word| *word != "none").or(words().next());
                kind = match word {
                    Some("inherit" | "unset" | "revert") => continue,
                    None | Some("disc" | "circle" | "square" | "initial") => "disc".to_owned(),
                    Some("lower-latin") => "lower-alpha".to_owned(),
                    Some("upper-latin") => "upper-alpha".to_owned(),
                    Some(word) => word.to_owned(),
                };
            }
            kind
        };
        match name {
            "ol" => {
                if attribute("reversed").is_some() {
                    // Its numbers go down from how many items follow.
                    self.marks.hidden = true;
                    self.marks_changed = true;
                }
                let next = attribute("start").and_then(html_integer).unwrap_or(1);
                let kind = kind("decimal");
                self.lists.push(List { kind, next });
                None
            }
            "ul" | "dir" | "menu" => {
                let kind = kind("disc");
                self.lists.push(List { kind, next: 1 });
                None
            }
            "li" => {
                let kind = kind(self.lists.last().map_or("disc", |list| &list.kind));
                let value = attribute("value").and_then(html_integer);
                let number = match self.lists.last_mut() {
                    Some(list) => {
                        let number = value.unwrap_or(list.next);
                        list.next = number.saturating_add(1);
                        number
                    }
                    None => value.unwrap_or(1),
                };
                match kind.as_str() {
                    "none" => None,
                    "disc" => Some("•".to_owned()),
                    "decimal" => Some(number.to_string()),
                    kind => Some(format!("{kind} {number}")),
                }
            }
            _ => None,
        }
    }

    pub fn close(&mut self, opened: Opened) {
        self.marks_changed |= self.marks != opened.marks;
        self.marks = opened.marks;
        self.size = opened.size;
        self.only_left_to_right = opened.only_left_to_right;
        if let Some(oddity) = opened.oddity {
            let oddity = &mut self.oddities[oddity];
            oddity.to = self.text.len();
            self.inherited -= usize::from(oddity.inherited);
        }
        if opened.list {
            self.lists.pop();
        }
        if opened.line {
            self.line_start = true;
            self.gap = Gap::Edge;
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
            compared.gap = Gap::Edge;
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
        let Ok(quote) = self
            .quote_starts
            .binary_search_by_key(&start, |quote| quote.at)
        else {
            return false;
        };
        start >= self.unquoted_end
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
            && self.is_as_odd(self.quote_starts[quote], earlier, length)
    }

    /// Whether the same elements of the quote and of what it repeats do the
    /// same to their text, and none of them may hide any.
    fn is_as_odd(&self, quote: QuoteStart, earlier: &Self, length: usize) -> bool {
        // An empty one right before the quote can stand in it.
        let own = self
            .oddities
            .iter()
            .filter(|odd| odd.to > quote.before || odd.from == quote.before)
            .map(|odd| {
                let place = |at: usize| at.saturating_sub(quote.at);
                (place(odd.from), place(odd.to).min(length), odd)
            });
        let repeated = earlier
            .oddities
            .iter()
            .filter(|odd| odd.from < length || length == earlier.text.len())
            .map(|odd| (odd.from, odd.to.min(length), odd));
        own.map(Some)
            .chain(std::iter::repeat(None))
            .zip(repeated.map(Some).chain(std::iter::repeat(None)))
            .take_while(|pair| !matches!(pair, (None, None)))
            .all(|pair| match pair {
                (Some((from, to, own)), Some((start, end, odd))) => {
                    (from, to) == (start, end) && own.what == odd.what && !own.hides && !odd.hides
                }
                _ => false,
            })
    }
}

/// What an element does to its text that has to be the same elsewhere.
#[derive(Default)]
struct Found {
    what: Vec<String>,
    hides: bool,
    inherited: bool,
}

impl Found {
    fn add(&mut self, effect: Effect, property: &str, value: &str) {
        if effect > Effect::Harmless {
            self.hides |= effect == Effect::Hides;
            self.inherited |= is_inherited(property);
            self.what.push(format!("{property}:{value}"));
        }
    }
}

fn is_page(name: &str) -> bool {
    matches!(name, "html" | "body")
}

/// A number as the engine reads it from an attribute: what follows the digits
/// is left out.
fn html_integer(value: &str) -> Option<i64> {
    let value = value.trim_start();
    let sign = usize::from(value.starts_with(['-', '+']));
    let digits = value[sign..]
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len() - sign);
    value[..sign + digits].parse::<i32>().ok().map(i64::from)
}

impl Marks {
    fn words(&self) -> String {
        let mut words = String::new();
        for (is, word) in [
            (self.struck, 's'),
            (self.inserted, 'i'),
            (self.bold, 'b'),
            (self.underlined, 'u'),
            (self.raised == Some(true), '^'),
            (self.raised == Some(false), '_'),
            (self.direction == Direction::RightToLeft, 'r'),
            (self.direction == Direction::OfText, 'a'),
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

    fn color(&mut self, value: &str) {
        match color(value) {
            Color::Same => {}
            Color::Is(color) => self.color = Some(color),
            Color::Unknown => self.hidden = true,
        }
    }

    /// Whether the text has nearly the color of what is behind it.
    fn are_unreadable(&self, page: Rgb) -> bool {
        let behind = match self.background.as_deref() {
            None => page,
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

/// The line that programs write above a quote, with the date and the name or
/// address of whom they quote.
fn is_attribution(line: &str) -> bool {
    let numbers = line
        .split(|c: char| !c.is_numeric())
        .filter(|number| !number.is_empty())
        .count();
    line.len() < 500 && line.ends_with([':', '：']) && (numbers >= 3 || line.contains('@'))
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

/// Letters written from right to left, and signs that turn text that way.
fn is_right_to_left(c: char) -> bool {
    matches!(
        c,
        '\u{590}'..='\u{8ff}'
            | '\u{200f}'
            | '\u{202b}'
            | '\u{202e}'
            | '\u{2067}'
            | '\u{fb1d}'..='\u{fdff}'
            | '\u{fe70}'..='\u{fefe}'
            | '\u{10800}'..='\u{10fff}'
            | '\u{1e800}'..='\u{1efff}'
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
    near.contains("----------") || near.to_lowercase().contains("forwarded message")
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
    /// The messages it repeats.
    pub messages: Vec<i64>,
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
    message: Option<i64>,
}

impl Version {
    fn new(text: ComparedText) -> Self {
        Self {
            text,
            start: None,
            message: None,
        }
    }

    fn compare(&mut self, message: i64, earlier: &ComparedText) {
        if self.start.is_none() && !self.text.restyled && !earlier.restyled {
            let len = self.text.text.len();
            self.start = repeated_lengths(&self.text.text, &earlier.text)
                .find(|&length| self.text.quotes_from(len - length, earlier, length))
                .map(|length| len - length);
            self.message = self.start.map(|_| message);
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

    fn compare(&mut self, message: i64, earlier: &Body) {
        // As the reader shows it.
        let earlier = match (earlier.own_html(), &earlier.text) {
            (Some(html), _) => ComparedText::of_html(html),
            (None, text) => text.as_deref().map(ComparedText::of_text),
        };
        if let Some(earlier) = earlier {
            for own in [&mut self.html, &mut self.text].into_iter().flatten() {
                own.compare(message, &earlier);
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
        let versions = [&self.html, &self.text].into_iter().flatten();
        RepeatedEnd {
            html: end(&self.html),
            text: end(&self.text),
            messages: versions.filter_map(|version| version.message).collect(),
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
    seen: bool,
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
/// quote of, the newest first, and no more than may be read. One that is
/// unread doesn't count, as nobody saw its text. It reads how long their
/// bodies are, and not the bodies.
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
                COALESCE(octet_length(b.html_body), 0) + COALESCE(octet_length(b.text_body), 0),
                m.is_read = 1 OR m.is_outgoing = 1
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
                seen: row.get(7)?,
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
        .filter(|message| message.seen && message.is_answered_by(recipients, &writers, &own))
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
    /// The messages of a conversation that others sent and that are unread.
    pub async fn unread_in_thread(&self, thread_id: i64) -> Result<Vec<i64>> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .prepare_cached(
                        "SELECT id FROM messages
                         WHERE thread_id = ?1 AND is_read = 0 AND is_outgoing = 0",
                    )?
                    .query_map([thread_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Whether all of these messages are here and none is unread.
    pub async fn are_read(&self, ids: Vec<i64>) -> bool {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare_cached(
                    "SELECT is_read = 1 OR is_outgoing = 1 FROM messages WHERE id = ?1",
                )?;
                for id in ids {
                    let read = statement.query_row([id], |row| row.get(0)).optional()?;
                    if read != Some(true) {
                        return Ok(false);
                    }
                }
                Ok(true)
            })
            .await
            .unwrap_or(false)
    }

    /// How a message ends where it repeats an earlier message of its
    /// conversation that is stored on this device. It reads one body after
    /// the other until it finds the quoted one, so nothing else that asks the
    /// database waits long.
    ///
    /// `was_unread` tells of messages that were unread when the conversation
    /// opened and may have been marked as read since. It is asked after the
    /// database, so one that is noted before it is marked is never missed.
    pub async fn repeated_end(
        &self,
        reply: ReplyBody,
        was_unread: impl Fn(i64) -> bool + Send,
    ) -> RepeatedEnd {
        let started = Instant::now();
        let ReplyBody {
            thread_id,
            date,
            recipients,
            body,
        } = reply;
        let mut earlier = self
            .db
            .read(move |conn| earlier_messages(conn, thread_id, date, &recipients))
            .await
            .unwrap_or_default();
        earlier.retain(|&id| !was_unread(id));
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
                shown.compare(id, &earlier);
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
