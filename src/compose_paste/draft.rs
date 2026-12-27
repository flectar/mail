//! Drafts whose HTML another app wrote (#1474). They open with what the composer can hold of
//! them, and show the rest in place: a table as a layout block, a picture on the web as a box,
//! and a quote at the end that holds more than quoted lines as the original below a reply.
//!
//! What goes out is what the person saw, so text that the HTML hides isn't kept. It counts as
//! hidden only when nothing could show it: whatever isn't understood here counts as showing,
//! because a person can delete what shows too much, and can't miss what they never see.

use super::{
    HIDDEN_ELEMENTS, MAX_HTML_BYTES, NORMAL_PX, Part, Reader, css_px, css_size_px, font_size_px,
    is_zero_length, parse_color, parts, push_start_tag, push_text,
};
use crate::compose_quote::ComposeQuote;
use crate::email_document::{css_remote, is_remote};
use crate::rich_compose::{
    CharacterStyle, ComposeStyleRun, LayoutBlock, OBJECT_PLACEHOLDER, Rgb, quoted_plain_text,
};
use std::{borrow::Cow, sync::Arc};

/// What a draft holds, as the composer shows it.
pub(crate) struct Draft {
    pub(crate) text: String,
    pub(crate) runs: Vec<ComposeStyleRun>,
    /// The quote at its end, when quoted lines can't hold what's in it.
    pub(crate) quote: Option<ComposeQuote>,
    /// Its HTML, cleaned as an original we quote is, to keep while nothing in it changes.
    /// `None` when it holds text the composer doesn't show.
    pub(crate) html: Option<String>,
}

/// Reads the HTML of a draft for a message whose default text style is `base`. `None` when
/// nothing in it shows.
pub(crate) fn read(html: &str, base: &CharacterStyle) -> Option<Draft> {
    let (html, pictures) = take_pictures(html);
    if html.len() > MAX_HTML_BYTES {
        return None;
    }
    let cleaned = flectar_mail_core::mime::sanitize_html(&html);
    let body = crate::email_document::quoted_body(&cleaned);
    let mut nodes = tree(parts(&body.html));
    let pictured = has_page_picture(&cleaned);
    let around = Inherited {
        sure: !pictured,
        bared: pictured,
        unread: body.unstyled || has_unread_rules(&cleaned) || nodes.iter().any(colors_others),
        ..Inherited::default()
    };
    let hidden = prune(&mut nodes, &around);
    let html = (!hidden).then(|| pictures.put_back(&written(&nodes, true)));

    // A table around the whole message can hold the quote at its end too.
    unframe(&mut nodes);
    let quote = take_last_quote(&mut nodes, &mut String::new()).and_then(|(mut quote, look)| {
        leave_out_faint(&mut quote);
        let (text, runs) = reading(std::slice::from_ref(&quote), &pictures, false).finish(base)?;
        Some(ComposeQuote::of_draft(
            &pictures.put_back(&in_look(&look, &written(&[quote], false))),
            quoted_plain_text(&text, &runs),
        ))
    });
    unframe(&mut nodes);
    let (mut text, mut runs) = match reading(&nodes, &pictures, true).finish(base) {
        Some(read) => read,
        None if quote.is_some() => Default::default(),
        None => return None,
    };
    // There is always a line to write on below a table.
    if text.ends_with(OBJECT_PLACEHOLDER)
        && runs.last().is_some_and(|run| run.style.layout().is_some())
    {
        runs.push(ComposeStyleRun {
            range: text.len()..text.len() + 1,
            style: base.clone(),
        });
        text.push('\n');
    }
    Some(Draft {
        text,
        runs,
        quote,
        html,
    })
}

/// `nodes` read into text, with their tables and rules as layout blocks when `blocks`.
fn reading(nodes: &[Node], pictures: &Pictures, blocks: bool) -> Reader {
    let spaced = has_empty_paragraph(nodes, blocks);
    let mut reader = Reader::new(true, if spaced { 1 } else { 2 });
    reader.draft = true;
    read_nodes(&mut reader, nodes, pictures, blocks, "");
    reader
}

/// Whether empty paragraphs are the lines between the others. Those in a table that is kept
/// say nothing about the text.
fn has_empty_paragraph(nodes: &[Node], blocks: bool) -> bool {
    nodes.iter().any(|node| match node {
        Node::Element { name, children, .. } => {
            !(blocks && name == "table")
                && (name == "p" && node.is_blank() || has_empty_paragraph(children, blocks))
        }
        Node::Text(_) | Node::Lost(_) | Node::Faint(_) => false,
    })
}

fn read_nodes(reader: &mut Reader, nodes: &[Node], pictures: &Pictures, blocks: bool, look: &str) {
    for node in nodes {
        let Node::Element {
            name,
            attributes,
            children,
        } = node
        else {
            if let Node::Text(text) | Node::Lost(text) | Node::Faint(text) = node {
                reader.part(Part::Text(pictures.put_back(text)));
            }
            continue;
        };
        // Lines of a list or a quote hold no table.
        if blocks && matches!(name.as_str(), "table" | "hr") {
            let html = in_look(look, &written(std::slice::from_ref(node), false));
            if let Some(block) = LayoutBlock::of_draft(&pictures.put_back(&html)) {
                reader.layout(Arc::new(block));
            }
            continue;
        }
        let attributes = attributes
            .iter()
            .map(|(attribute, value)| (attribute.clone(), pictures.put_back(value)))
            .collect::<Vec<_>>();
        let inside = format!("{look}{}", inherited_look(name, &attributes));
        reader.part(Part::Start {
            name: name.clone(),
            attributes,
            self_closing: false,
        });
        if !is_void(name) {
            let blocks =
                blocks && !matches!(name.as_str(), "blockquote" | "ul" | "ol" | "dl" | "pre");
            read_nodes(reader, children, pictures, blocks, &inside);
            reader.part(Part::End(name.clone()));
        }
    }
}

/// The files of a draft's pictures, which its HTML holds, out of the way while it's read.
pub(crate) struct Pictures(Vec<String>);

const PICTURE: &str = "cid:flectar-picture-";

pub(crate) fn take_pictures(html: &str) -> (String, Pictures) {
    let mut without = String::with_capacity(html.len().min(MAX_HTML_BYTES));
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
    (without, Pictures(pictures))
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

impl Pictures {
    pub(super) fn files(&self) -> impl Iterator<Item = Vec<u8>> {
        let uris = self.0.iter();
        uris.filter_map(|uri| crate::rich_compose::data_uri_file(uri))
    }

    /// Whether they take more room in `html` than they did where they came from, as one does
    /// that a rule of a style sheet gives to many elements.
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
        used > self.0.iter().map(String::len).sum::<usize>()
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

enum Node {
    Element {
        name: String,
        attributes: Vec<(String, String)>,
        children: Vec<Node>,
    },
    Text(String),
    /// Text that shows where the draft was written, but would be lost in a layout block, which
    /// keeps no picture behind it, for example.
    Lost(String),
    /// Text in the color of what's behind it. As a line of the message it can be read.
    Faint(String),
}

impl Node {
    fn is(&self, wanted: &str) -> bool {
        matches!(self, Self::Element { name, .. } if name == wanted)
    }

    /// Whether nothing in it shows.
    fn is_blank(&self) -> bool {
        match self {
            Self::Text(text) | Self::Lost(text) | Self::Faint(text) => is_blank(text),
            Self::Element { name, children, .. } => {
                !matches!(name.as_str(), "img" | "hr") && children.iter().all(Self::is_blank)
            }
        }
    }

    fn has_text(&self) -> bool {
        match self {
            Self::Text(text) | Self::Lost(text) | Self::Faint(text) => !is_blank(text),
            Self::Element { children, .. } => children.iter().any(Self::has_text),
        }
    }

    /// Whether it, or an element in it, is one that `wanted` picks.
    fn holds(&self, wanted: &dyn Fn(&str) -> bool) -> bool {
        matches!(self, Self::Element { name, children, .. }
            if wanted(name) || children.iter().any(|child| child.holds(wanted)))
    }
}

/// White space, and the characters without a width that fill the line a mailbox shows.
fn is_blank(text: &str) -> bool {
    text.chars().all(|character| {
        character.is_whitespace()
            || matches!(
                character,
                '\u{ad}' | '\u{34f}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}'
            )
    })
}

fn is_void(name: &str) -> bool {
    matches!(
        name,
        "br" | "hr" | "img" | "wbr" | "col" | "area" | "input" | "meta" | "link"
    )
}

/// The elements of cleaned HTML, which closes all it opens.
fn tree(parts: Vec<Part>) -> Vec<Node> {
    let mut open: Vec<Node> = Vec::new();
    let mut nodes = Vec::new();
    for part in parts {
        match part {
            Part::Start {
                name, attributes, ..
            } => {
                let void = is_void(&name);
                let element = Node::Element {
                    name,
                    attributes,
                    children: Vec::new(),
                };
                if void {
                    push_inside(&mut open, &mut nodes, element);
                } else {
                    open.push(element);
                }
            }
            Part::End(name) => {
                if let Some(index) = open.iter().rposition(|node| node.is(&name)) {
                    close_to(&mut open, &mut nodes, index);
                }
            }
            Part::Text(text) => push_inside(&mut open, &mut nodes, Node::Text(text)),
            Part::Comment(_) => {}
        }
    }
    close_to(&mut open, &mut nodes, 0);
    nodes
}

fn close_to(open: &mut Vec<Node>, nodes: &mut Vec<Node>, depth: usize) {
    while open.len() > depth {
        if let Some(node) = open.pop() {
            push_inside(open, nodes, node);
        }
    }
}

/// Puts `node` in the innermost of the `open` elements, or else in `nodes`.
fn push_inside(open: &mut [Node], nodes: &mut Vec<Node>, node: Node) {
    match open.last_mut() {
        Some(Node::Element { children, .. }) => children.push(node),
        _ => nodes.push(node),
    }
}

/// `nodes` as HTML: all of it when `whole`, or else as the composer shows it, without the text
/// that can't be told from what's behind it.
fn written(nodes: &[Node], whole: bool) -> String {
    fn write(output: &mut String, nodes: &[Node], whole: bool) {
        for node in nodes {
            match node {
                Node::Text(text) => push_text(output, text),
                Node::Lost(text) | Node::Faint(text) if whole => push_text(output, text),
                Node::Lost(text) => {
                    let style = [("style", "color:#202124;background-color:#ffffff")];
                    push_start_tag(output, "span", style);
                    push_text(output, text);
                    output.push_str("</span>");
                }
                Node::Faint(_) => {}
                Node::Element {
                    name,
                    attributes,
                    children,
                } => {
                    let attributes = if whole {
                        Cow::Borrowed(attributes)
                    } else {
                        Cow::Owned(block_attributes(name, attributes))
                    };
                    let attributes = attributes
                        .iter()
                        .map(|(name, value)| (name.as_str(), value.as_str()));
                    push_start_tag(output, name, attributes);
                    if !is_void(name) {
                        write(output, children, whole);
                        output.push_str("</");
                        output.push_str(name);
                        output.push('>');
                    }
                }
            }
        }
    }
    let mut output = String::new();
    write(&mut output, nodes, whole);
    output
}

/// The attributes of `element` as the composer draws it in a block. Only what is understood
/// here goes in, so that a block shows all the text that counts as showing.
fn block_attributes(element: &str, attributes: &[(String, String)]) -> Vec<(String, String)> {
    attributes
        .iter()
        .filter_map(|(name, value)| {
            let value = match name.as_str() {
                "style" => block_style(element, value),
                "bgcolor" if !is_column(element) => {
                    let color = parse_color(&legacy_color(value.trim()))??;
                    format!("#{color:06x}")
                }
                "bgcolor" | "background" | "hidden" | "nowrap" => return None,
                "width" | "height" | "border" | "cellpadding" | "cellspacing" | "hspace"
                | "vspace"
                    if !is_modest(value) =>
                {
                    return None;
                }
                _ => value.clone(),
            };
            (name != "style" || !value.is_empty()).then(|| (name.clone(), value))
        })
        .collect()
}

/// The `style` of `element` for [`block_attributes`]. What could cut its text off, move it
/// away or leave it without its color stays out.
fn block_style(element: &str, style: &str) -> String {
    let lower = Style::of(style);
    let mut kept: Vec<String> = Vec::new();
    let mut add = |name: &str, value: &str| kept.push(format!("{name}:{value}"));

    if let Some(value) = lower.last(&["color"]) {
        match parse_color(value) {
            Some(Some(color)) if is_translucent(value) || value.starts_with("rgb") => {
                add("color", &format!("#{color:06x}"));
            }
            Some(Some(_)) => add("color", value),
            None if is_inherited(value) => add("color", value),
            _ => {}
        }
    }
    if let Some(color) = own_background(element, &lower) {
        add("background-color", &format!("#{color:06x}"));
    }
    let sized = match lower.last(&["font", "font-size"]) {
        Some(value) => {
            let (size, line) = font_size(value);
            let understood = is_inherited(value)
                || is_zero_length(size)
                || css_size_px(size, NORMAL_PX).is_some_and(|px| px <= 200.0);
            let understood = understood && line.is_none_or(is_line_height);
            if !understood {
                add("font-size", &format!("{NORMAL_PX}px"));
            }
            understood
        }
        None => true,
    };

    let display = lower.last(&["display"]);
    let picture = matches!(element, "img" | "hr");
    // It grows to what it holds, whatever its size.
    let grows =
        is_table_part(element) && display.is_none_or(|display| display.starts_with("table"));
    for (name, value) in Style::cased(style).values() {
        let name = name.to_ascii_lowercase();
        let name = name.as_str();
        let value_lower = value.to_ascii_lowercase();
        let value_lower = value_lower.as_str();
        if ["url(", "calc(", "var("]
            .iter()
            .any(|function| value_lower.contains(function))
        {
            continue;
        }
        match name {
            "font" | "font-size" if sized => add(name, value),
            "display" if is_shown_display(value_lower) => add(name, value_lower),
            "line-height" if is_line_height(value_lower) => add(name, value),
            "white-space" => match value_lower {
                "normal" | "pre-wrap" | "pre-line" | "break-spaces" => add(name, value_lower),
                "pre" => add(name, "pre-wrap"),
                _ => {}
            },
            "vertical-align"
                if value_lower
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'-') =>
            {
                add(name, value_lower);
            }
            "width" | "min-width" | "max-width" => {
                if picture || grows && name != "max-width" {
                    if is_modest(value_lower) {
                        add(name, value);
                    }
                } else if is_wide(value_lower) {
                    add(name, value);
                    add("overflow-wrap", "break-word");
                }
            }
            "height" if is_modest(value_lower) => {
                add(if picture || grows { name } else { "min-height" }, value);
            }
            "min-height" if is_modest(value_lower) => add(name, value),
            "max-height" if picture && is_modest(value_lower) => add(name, value),
            "text-indent" | "letter-spacing" | "word-spacing" | "margin" | "margin-top"
            | "margin-right" | "margin-bottom" | "margin-left" | "padding" | "padding-top"
            | "padding-right" | "padding-bottom" | "padding-left"
                if is_modest(value_lower) =>
            {
                add(name, value);
            }
            _ if name.starts_with("border") && !name.contains("image") => {
                if is_modest(value_lower) {
                    add(name, value);
                }
            }
            "font-family" | "font-style" | "font-weight" | "font-variant" | "font-stretch"
            | "text-align" | "text-transform" | "word-break" | "word-wrap" | "overflow-wrap"
            | "direction" | "box-sizing" | "float" | "clear" => add(name, value),
            _ if name.starts_with("list-style")
                || name.starts_with("text-decoration") && !has_length(value_lower) =>
            {
                add(name, value);
            }
            _ => {}
        }
    }
    if is_flow_root(element, &lower) {
        add("display", "flow-root");
    }
    kept.join(";")
}

/// The color that the `style` of an element lays behind what it holds.
fn own_background(element: &str, style: &Style) -> Option<Rgb> {
    style
        .last(&["background", "background-color"])
        .filter(|_| !is_column(element))
        .and_then(background_color)
        .flatten()
}

/// Whether [`block_style`] makes the element a `flow-root`: what floats inside then stays in
/// it, and so over its color.
fn is_flow_root(element: &str, style: &Style) -> bool {
    let cut = style
        .last(&["overflow"])
        .is_some_and(|value| value != "visible");
    (cut || own_background(element, style).is_some())
        && element != "li"
        && matches!(style.last(&["display"]), None | Some("block"))
        && is_box(element, style)
}

/// Whether a `text-decoration` says how thick its line is, which could cover the text.
fn has_length(value: &str) -> bool {
    let color = value.find("rgb").and_then(|start| {
        let end = start + value[start..].find(')')?;
        Some(format!("{}{}", &value[..start], &value[end + 1..]))
    });
    let value = color.as_deref().unwrap_or(value);
    value.contains('(')
        || value.split_whitespace().any(|word| {
            word.starts_with(|character: char| {
                character.is_ascii_digit() || matches!(character, '.' | '+' | '-')
            })
        })
}

fn is_inherited(value: &str) -> bool {
    matches!(value, "inherit" | "unset" | "currentcolor")
}

fn is_column(element: &str) -> bool {
    matches!(element, "col" | "colgroup")
}

/// Whether an element with this `display` shows what it holds.
fn is_shown_display(value: &str) -> bool {
    matches!(
        value,
        "block"
            | "inline"
            | "inline-block"
            | "flow-root"
            | "list-item"
            | "flex"
            | "inline-flex"
            | "grid"
            | "table"
            | "inline-table"
            | "table-row"
            | "table-row-group"
            | "table-header-group"
            | "table-footer-group"
            | "table-cell"
            | "table-caption"
    )
}

/// Whether the lengths in `value` are understood, and neither negative nor so large that they
/// take the text out of sight.
fn is_modest(value: &str) -> bool {
    value
        .split(|character: char| {
            character.is_whitespace() || matches!(character, ',' | '(' | ')' | '/')
        })
        .all(|word| {
            let end = word
                .find(|character: char| {
                    !character.is_ascii_digit() && !matches!(character, '.' | '-' | '+')
                })
                .unwrap_or(word.len());
            let (number, unit) = word.split_at(end);
            if number.is_empty() {
                return true;
            }
            let largest = match unit {
                "" | "px" | "pt" => 1000.0,
                "em" | "rem" | "ex" | "ch" => 40.0,
                "in" => 10.0,
                "cm" => 25.0,
                "mm" => 250.0,
                "pc" => 60.0,
                "%" => 100.0,
                _ => return false,
            };
            number
                .parse::<f32>()
                .is_ok_and(|number| (0.0..=largest).contains(&number))
        })
}

/// Whether a box of this width has room for a word.
fn is_wide(value: &str) -> bool {
    match value.strip_suffix('%') {
        Some(part) => part.parse::<f32>().is_ok_and(|part| part >= 20.0) && is_modest(value),
        None => {
            matches!(value, "auto" | "none")
                || is_modest(value) && css_size_px(value, NORMAL_PX).is_some_and(|px| px >= 100.0)
        }
    }
}

/// Whether lines of this height don't cover each other.
fn is_line_height(value: &str) -> bool {
    value == "normal"
        || is_inherited(value)
        || match value.parse::<f32>() {
            Ok(lines) => (0.5..=10.0).contains(&lines),
            Err(_) => css_size_px(value, NORMAL_PX).is_some_and(|px| (8.0..=200.0).contains(&px)),
        }
}

/// The size in a `font` or a `font-size`, and the line height that can follow it. The size
/// comes after the number of a weight.
fn font_size(value: &str) -> (&str, Option<&str>) {
    let mut words = value
        .split_whitespace()
        .map(|word| match word.split_once('/') {
            Some((size, line)) => (size, Some(line)),
            None => (word, None),
        });
    words
        .find(|(size, _)| is_zero_length(size) || css_size_px(size, 1.0).is_some())
        .unwrap_or((value, None))
}

/// `style` without the pictures it takes from the web, which the composer never loads, but
/// whoever gets the message would. `None` when it takes none.
fn without_web_backgrounds(style: &str) -> Option<String> {
    let mut changed = false;
    let kept = split_style(style)
        .filter_map(|declaration| {
            if !css_remote(declaration) {
                return Some(Cow::Borrowed(declaration));
            }
            changed = true;
            let lower = declaration.to_ascii_lowercase();
            let (name, value) = lower.split_once(':')?;
            match background_color(value).filter(|_| name.trim() == "background") {
                Some(Some(color)) => Some(Cow::Owned(format!("background-color:#{color:06x}"))),
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    changed.then(|| kept.join(";"))
}

/// The color in a `background`, as [`parse_color`] gives it.
fn background_color(value: &str) -> Option<Option<Rgb>> {
    parse_color(value).or_else(|| value.split_whitespace().find_map(parse_color))
}

/// What text takes from the elements around it.
#[derive(Clone)]
struct Inherited {
    px: f32,
    visible: bool,
    ink: Ink,
    /// The color behind it, as far as it can be read here.
    behind: Rgb,
    /// Whether that color is all there is behind it.
    sure: bool,
    /// What is behind a box in it instead: the color of an inline element is only behind its
    /// own lines (CSS 2.1, 9.2.1.1).
    behind_box: Option<Backdrop>,
    /// What is behind an element that floats in it instead, and can hang out of it.
    behind_float: Option<Backdrop>,
    /// What is behind the caption of the table it is in.
    behind_caption: Option<Backdrop>,
    /// Something behind it was taken out, which it may need to be read.
    bared: bool,
    /// Its color alone doesn't draw it: it has a shadow, for example.
    adorned: bool,
    /// Something in the message can color what's behind any text, and it isn't known where.
    unread: bool,
}

/// The color of text.
#[derive(Clone, Copy)]
enum Ink {
    Solid(Rgb),
    /// As it looks on white.
    Translucent(Rgb),
    Transparent,
    Unknown,
}

const PAGE: Rgb = 0xff_ff_ff;

impl Default for Inherited {
    fn default() -> Self {
        Self {
            px: NORMAL_PX,
            visible: true,
            ink: Ink::Solid(0),
            behind: PAGE,
            sure: true,
            behind_box: None,
            behind_float: None,
            behind_caption: None,
            bared: false,
            adorned: false,
            unread: false,
        }
    }
}

impl Inherited {
    /// Whether text has the color of what's behind it, as far as that can be read here.
    fn blends_in(&self) -> bool {
        match self.ink {
            Ink::Solid(color) => looks_alike(color, self.behind),
            Ink::Translucent(color) => looks_alike(color, self.behind),
            Ink::Transparent => true,
            Ink::Unknown => false,
        }
    }

    /// Whether nothing else can be behind the text, or draw it.
    fn is_sure(&self) -> bool {
        let ink = match self.ink {
            Ink::Translucent(_) => self.behind == PAGE,
            Ink::Solid(_) | Ink::Transparent => true,
            Ink::Unknown => false,
        };
        ink && self.sure && !self.adorned && !self.unread
    }

    /// What the text in an element takes from it, and from what is around that.
    fn inside(&self, name: &str, attributes: &[(String, String)], style: &Style) -> Self {
        let mut inside = self.clone();
        let flow = Flow::of(name, style);
        inside.step_out(flow);
        let around = Backdrop {
            color: inside.behind,
            sure: inside.sure,
            bared: inside.bared,
        };
        match name {
            // A link has a color of its own, and so has marked text.
            "a" if attribute(attributes, "href").is_some() => inside.ink = Ink::Solid(0x00_00_ee),
            "mark" => {
                inside.ink = Ink::Solid(0);
                inside.lay(Some(Some(0xff_ff_00)), false);
            }
            "font" => {
                if let Some(color) = attribute(attributes, "color") {
                    inside.ink = ink(&legacy_color(color), self.ink);
                }
                if let Some(px) = attribute(attributes, "size").and_then(font_size_px) {
                    inside.px = px;
                }
            }
            _ => {}
        }
        if let Some(color) = attribute(attributes, "bgcolor").filter(|_| is_table_part(name)) {
            inside.lay(parse_color(&legacy_color(color)), false);
        }
        if attribute(attributes, "background").is_some() {
            inside.sure = false;
        }

        if let Some(value) = style.last(&["color"]) {
            inside.ink = ink(value, self.ink);
        }
        if let Some(value) = style.last(&["background", "background-color"]) {
            let color = match value {
                "none" | "initial" | "unset" | "revert" => Some(None),
                value => background_color(value),
            };
            inside.lay(color, is_translucent(value));
        }
        let laid = inside.behind != around.color || inside.sure && !around.sure;
        if laid {
            match flow {
                Flow::Inline => {
                    inside.behind_box.get_or_insert(around);
                    inside.behind_float.get_or_insert(around);
                }
                Flow::Block => {
                    inside.behind_float.get_or_insert(around);
                }
                Flow::Root | Flow::Float | Flow::Table | Flow::Caption => {}
            }
        }
        if flow == Flow::Table {
            inside.behind_caption = laid.then_some(around);
        }
        if style.values().any(|(name, value)| {
            name.starts_with("background")
                && (value.contains("url(") || value.contains("gradient("))
        }) {
            inside.sure = false;
        }
        inside.adorned |= style.values().any(|(name, value)| {
            matches!(name, "text-shadow" | "filter" | "mix-blend-mode") && value != "none"
                || name.starts_with("-webkit-text-")
                || name.ends_with("background-clip")
        });
        for (name, value) in style.values() {
            match name {
                "font-size" => inside.px = size(value, self.px),
                "font" => inside.px = size(font_size(value).0, self.px),
                _ => {}
            }
        }
        if let Some(value) = style.last(&["visibility"]) {
            inside.visible = match value {
                "hidden" | "collapse" => false,
                "inherit" | "unset" => self.visible,
                _ => true,
            };
        }
        inside
    }

    /// Takes the color that's behind an element laid out as `flow`, where that isn't the one
    /// behind the text around it.
    fn step_out(&mut self, flow: Flow) {
        let behind = match flow {
            Flow::Inline => return,
            Flow::Float => self.behind_float.or(self.behind_box),
            Flow::Caption => self.behind_caption,
            Flow::Block | Flow::Root | Flow::Table => self.behind_box,
        };
        if let Some(behind) = behind {
            self.behind = behind.color;
            self.sure = false;
            self.bared |= behind.bared;
        }
        self.behind_box = None;
        if flow != Flow::Block {
            self.behind_float = None;
        }
    }

    /// Puts a color behind the text, as [`parse_color`] gives it.
    fn lay(&mut self, color: Option<Option<Rgb>>, translucent: bool) {
        match color {
            Some(None) => {}
            Some(Some(color)) => {
                self.sure = !translucent || self.sure && self.behind == PAGE;
                self.bared &= !self.sure;
                self.behind = color;
            }
            None => self.sure = false,
        }
    }
}

/// What is behind an element: [`Inherited::behind`] and what goes with it.
#[derive(Clone, Copy)]
struct Backdrop {
    color: Rgb,
    sure: bool,
    bared: bool,
}

/// How an element is laid out in a block, for the color behind what it holds.
#[derive(Clone, Copy, PartialEq)]
enum Flow {
    Inline,
    Block,
    /// A box that holds what floats in it.
    Root,
    Float,
    Table,
    Caption,
}

impl Flow {
    fn of(name: &str, style: &Style) -> Self {
        if matches!(style.last(&["float"]), Some("left" | "right")) {
            return Self::Float;
        }
        let display = style
            .last(&["display"])
            .filter(|value| is_shown_display(value));
        match display {
            Some("inline") => Self::Inline,
            Some("block") if is_flow_root(name, style) => Self::Root,
            Some("block" | "list-item") => Self::Block,
            Some("table" | "inline-table") => Self::Table,
            Some("table-caption") => Self::Caption,
            Some(_) => Self::Root,
            None if name == "table" => Self::Table,
            None if name == "caption" => Self::Caption,
            None if is_table_part(name) => Self::Root,
            None if is_flow_root(name, style) => Self::Root,
            None if is_box(name, style)
                || matches!(
                    name,
                    "figcaption" | "details" | "summary" | "hgroup" | "dir" | "menu"
                ) =>
            {
                Self::Block
            }
            None => Self::Inline,
        }
    }
}

/// A `font-size` in pixels, the usual one when it isn't understood.
fn size(value: &str, parent_px: f32) -> f32 {
    match value {
        "inherit" | "unset" => parent_px,
        value if is_zero_length(value) => 0.0,
        value => match css_size_px(value, parent_px) {
            Some(px) => px,
            // A part of nothing is nothing.
            None if css_size_px(value, 1.0).is_some() => 0.0,
            None => NORMAL_PX,
        },
    }
}

fn ink(value: &str, around: Ink) -> Ink {
    match parse_color(value) {
        Some(None) => Ink::Transparent,
        Some(Some(color)) if is_translucent(value) => Ink::Translucent(color),
        Some(Some(color)) => Ink::Solid(color),
        None if matches!(value, "inherit" | "unset" | "currentcolor") => around,
        None => Ink::Unknown,
    }
}

/// Whether a color may let through what's behind it.
fn is_translucent(value: &str) -> bool {
    value.contains("rgba(")
        || value.contains('/')
        || value.contains("rgb(") && value.matches(',').count() > 2
        || value
            .split_whitespace()
            .any(|word| word.starts_with('#') && matches!(word.len(), 5 | 9))
}

/// A color in an attribute, which can leave out the `#`.
fn legacy_color(value: &str) -> Cow<'_, str> {
    if value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        format!("#{value}").into()
    } else {
        value.into()
    }
}

/// Whether a picture is behind the whole of a document: what's quoted of it has none, so it
/// can't be told from there.
fn has_page_picture(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let pictured = |text: &str| text.contains("url(") || text.contains("gradient(");
    let body = lower.split_once("<body").is_some_and(|(_, rest)| {
        let tag = rest.split_once('>').map_or(rest, |(tag, _)| tag);
        tag.contains(" background=") || pictured(tag)
    });
    let ruled = sheets(&lower).any(|sheet| {
        sheet.split('}').any(|rule| {
            rule.split_once('{').is_some_and(|(selector, look)| {
                pictured(look)
                    && selector
                        .split(|character: char| !character.is_ascii_alphanumeric())
                        .any(|word| matches!(word, "body" | "html"))
            })
        })
    });
    body || ruled
}

/// The style sheets in a document.
fn sheets(html: &str) -> impl Iterator<Item = &str> {
    html.split("<style").skip(1).map(|sheet| {
        sheet
            .split_once("</style")
            .map_or(sheet, |(sheet, _)| sheet)
    })
}

/// Whether a style sheet has colors in rules that aren't copied onto the elements they match:
/// those inside another, as in `@media`, and those for some states and places.
fn has_unread_rules(html: &str) -> bool {
    sheets(&html.to_ascii_lowercase()).any(|sheet| {
        let mut depth = 0_usize;
        let mut quote = None;
        // The rule being read, its selector first, and what's in rules inside others.
        let (mut rule, mut inner) = (String::new(), String::new());
        let mut rest = sheet.chars();
        while let Some(character) = rest.next() {
            if quote.is_none() && character == '/' && rest.as_str().starts_with('*') {
                let comment = &rest.as_str()[1..];
                let end = comment.find("*/").map_or(comment.len(), |end| end + 2);
                rest = comment[end..].chars();
                continue;
            }
            match character {
                '\\' => {
                    rest.next();
                }
                // A string ends with its line at the latest.
                '\n' => quote = None,
                '"' | '\'' if quote == Some(character) => quote = None,
                '"' | '\'' if quote.is_none() => quote = Some(character),
                '{' if quote.is_none() => depth += 1,
                '}' if quote.is_none() => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        if is_for_some_places(&rule) {
                            return true;
                        }
                        rule.clear();
                        continue;
                    }
                }
                _ => {}
            }
            rule.push(character);
            if depth > 1 {
                inner.push(character);
            }
        }
        // A letter can be written as an escape.
        inner.contains("background") || inner.contains("color") || inner.contains('\\')
    })
}

/// Whether `rule` lays a color behind elements it finds in another way than by name. One for a
/// link under the pointer changes nothing before that.
fn is_for_some_places(rule: &str) -> bool {
    rule.split_once('{').is_some_and(|(selector, look)| {
        !selector.trim_start().starts_with('@')
            && look.contains("background")
            && selector.split(':').skip(1).any(|place| {
                !["hover", "active", "focus", "visited"]
                    .iter()
                    .any(|state| place.starts_with(state))
            })
    })
}

/// Whether `node`, or an element in it, can lay a color behind text that isn't in it, or that
/// isn't read here.
fn colors_others(node: &Node) -> bool {
    let Node::Element {
        name,
        attributes,
        children,
    } = node
    else {
        return false;
    };
    let style = Style::of(attribute(attributes, "style").unwrap_or_default());
    style
        .last(&["position"])
        .is_some_and(|position| position != "static")
        || style
            .values()
            .any(|(name, value)| name.starts_with("margin") && may_be_negative(value))
        || !children.is_empty() && lets_out(name, &style)
        || style
            .last(&["box-shadow"])
            .is_some_and(|shadow| shadow.contains("inset"))
        || is_column(name)
            && (attribute(attributes, "bgcolor").is_some()
                || style.last(&["background", "background-color"]).is_some())
        || children.iter().any(colors_others)
}

/// Whether a margin may move an element over what is before it.
fn may_be_negative(margin: &str) -> bool {
    margin.contains('(')
        || margin.split_whitespace().any(|side| {
            side.strip_prefix('-').is_some_and(|side| {
                side.starts_with(|first: char| first.is_ascii_digit() || first == '.')
            })
        })
}

/// Whether an element has no height for what it holds and doesn't cut it off, so that it's
/// over what comes next. The parts of a table grow instead.
fn lets_out(name: &str, style: &Style) -> bool {
    !is_table_part(name)
        && ["height", "max-height"]
            .into_iter()
            .any(|side| style.last(&[side]).is_some_and(is_zero_length))
        && matches!(style.last(&["overflow"]), None | Some("visible"))
}

fn attribute<'a>(attributes: &'a [(String, String)], wanted: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(name, _)| name == wanted)
        .map(|(_, value)| value.trim())
}

/// Takes out what doesn't show, pictures of a pixel or two from the web among it, and those
/// from the web behind the text. Returns whether some of the text doesn't show as it is.
fn prune(nodes: &mut Vec<Node>, around: &Inherited) -> bool {
    let mut hidden = false;
    nodes.retain_mut(|node| match node {
        Node::Lost(_) | Node::Faint(_) => true,
        Node::Text(text) => {
            if is_blank(text) {
                return true;
            }
            if around.px < 2.0 || !around.visible {
                hidden = true;
                return false;
            }
            if around.blends_in() || matches!(around.ink, Ink::Unknown) {
                let sure = around.is_sure();
                hidden |= sure || around.bared;
                let text = std::mem::take(text);
                *node = if sure {
                    Node::Faint(text)
                } else {
                    Node::Lost(text)
                };
            }
            true
        }
        Node::Element {
            name,
            attributes,
            children,
        } => {
            let style = Style::of(attribute(attributes, "style").unwrap_or_default());
            if HIDDEN_ELEMENTS.contains(&name.as_str())
                || attribute(attributes, "hidden").is_some() && style.last(&["display"]).is_none()
                || hides(name, &style, children)
            {
                hidden |= children.iter().any(Node::has_text);
                return false;
            }
            let mut inside = around.inside(name, attributes, &style);
            if matches!(name.as_str(), "img" | "hr") && !inside.visible {
                return false;
            }
            if name == "img" {
                let (width, height) = picture_size(attributes);
                let tiny = |side: Option<u32>| side.is_some_and(|side| side <= 2);
                return is_carried(attributes) || !tiny(width) && !tiny(height);
            }
            attributes.retain_mut(|(name, value)| match name.as_str() {
                "background" if is_remote(value) => {
                    inside.bared = true;
                    false
                }
                "style" => {
                    if let Some(kept) = without_web_backgrounds(value) {
                        inside.bared = true;
                        *value = kept;
                    }
                    true
                }
                _ => true,
            });
            hidden |= prune(children, &inside);
            true
        }
    });
    hidden
}

/// Takes out the text that can't be told from what's behind it.
fn leave_out_faint(node: &mut Node) {
    if let Node::Element { children, .. } = node {
        children.retain(|child| !matches!(child, Node::Faint(_)));
        children.iter_mut().for_each(leave_out_faint);
    }
}

fn looks_alike(one: Rgb, other: Rgb) -> bool {
    [16, 8, 0]
        .into_iter()
        .all(|shift| ((one >> shift) & 0xff).abs_diff((other >> shift) & 0xff) <= 8)
}

/// The declarations of a `style` as they are written, one with a `;` in its quotes or
/// parentheses whole.
fn split_style(style: &str) -> impl Iterator<Item = &str> {
    let mut quote = None;
    let mut depth = 0_usize;
    style.split(move |character: char| {
        match character {
            '"' | '\'' if quote == Some(character) => quote = None,
            '"' | '\'' if quote.is_none() => quote = Some(character),
            '(' if quote.is_none() => depth += 1,
            ')' if quote.is_none() => depth = depth.saturating_sub(1),
            ';' => return quote.is_none() && depth == 0,
            _ => {}
        }
        false
    })
}

/// The names and values of a `style`.
fn declarations(style: &str) -> impl Iterator<Item = (&str, &str)> {
    split_style(style).filter_map(|declaration| {
        let (name, value) = declaration.split_once(':')?;
        Some((
            name.trim(),
            value.trim().trim_end_matches("!important").trim_end(),
        ))
    })
}

/// The declarations of a `style` in lower case, those that win over others last.
pub(super) struct Style(Vec<(String, String)>);

impl Style {
    pub(super) fn of(style: &str) -> Self {
        Self::cased(&style.to_ascii_lowercase())
    }

    /// [`Self::of`] as it is written.
    fn cased(style: &str) -> Self {
        let (important, others) = split_style(style)
            .partition::<Vec<_>, _>(|declaration| declaration.trim_end().ends_with("!important"));
        Self(
            others
                .into_iter()
                .chain(important)
                .flat_map(declarations)
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
        )
    }

    fn values(&self) -> impl DoubleEndedIterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// The value that counts, of the properties `wanted`.
    pub(super) fn last(&self, wanted: &[&str]) -> Option<&str> {
        self.values()
            .rev()
            .find(|(name, _)| wanted.contains(name))
            .map(|(_, value)| value)
    }
}

/// The parts of a table, which grow to what they hold: a cell that is `max-width:0` only has
/// its text cut to the width of its column.
fn is_table_part(name: &str) -> bool {
    matches!(
        name,
        "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "caption"
    )
}

/// Whether an element is a box of its own, which can have a size.
fn is_box(name: &str, style: &Style) -> bool {
    if is_table_part(name) {
        return false;
    }
    match style.last(&["display"]) {
        Some(display) => matches!(
            display,
            "block" | "inline-block" | "flow-root" | "list-item" | "flex" | "grid"
        ),
        None => {
            matches!(
                name,
                "div"
                    | "p"
                    | "section"
                    | "article"
                    | "main"
                    | "center"
                    | "blockquote"
                    | "address"
                    | "header"
                    | "footer"
                    | "nav"
                    | "aside"
                    | "figure"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "ul"
                    | "ol"
                    | "li"
                    | "dl"
                    | "dt"
                    | "dd"
                    | "pre"
            ) || matches!(style.last(&["float"]), Some("left" | "right"))
                || matches!(style.last(&["position"]), Some("absolute" | "fixed"))
        }
    }
}

/// Whether nothing could show an element with `style` and the `children` in it.
fn hides(name: &str, style: &Style, children: &[Node]) -> bool {
    let far_away = |side: &str| {
        style
            .last(&[side])
            .and_then(css_px)
            .is_some_and(|px| px <= -5000.0)
    };
    style.last(&["display"]) == Some("none")
        || style.last(&["opacity"]).is_some_and(|value| {
            let (number, whole) = value
                .strip_suffix('%')
                .map_or((value, 1.0), |number| (number, 100.0));
            number
                .parse::<f32>()
                .is_ok_and(|shown| shown / whole < 0.03)
        })
        || matches!(style.last(&["position"]), Some("absolute" | "fixed"))
            && (far_away("left") || far_away("top"))
        || is_box(name, style)
            && (far_away("text-indent") && is_one_line(children) || is_shut(style))
}

/// Whether `children` are a line of text at most, which is all that an indent moves.
fn is_one_line(children: &[Node]) -> bool {
    fn length(nodes: &[Node]) -> Option<usize> {
        nodes.iter().try_fold(0, |sum: usize, node| match node {
            Node::Text(text) | Node::Lost(text) | Node::Faint(text) => Some(sum + text.len()),
            Node::Element { name, children, .. } => {
                matches!(
                    name.as_str(),
                    "a" | "b" | "strong" | "i" | "em" | "span" | "font"
                )
                .then_some(())?;
                Some(sum + length(children)?)
            }
        })
    }
    length(children).is_some_and(|length| length < 300)
}

/// Whether a box is a pixel or less in a direction, and cuts off what is larger.
fn is_shut(style: &Style) -> bool {
    let is_gone = |side: &str| {
        style.last(&[side]).is_some_and(|value| {
            !value.ends_with('%')
                && (is_zero_length(value)
                    || value
                        .strip_suffix("px")
                        .and_then(css_px)
                        .is_some_and(|px| (0.0..=1.0).contains(&px)))
        })
    };
    // Room around the text inside the box shows it, and a flexible box can grow.
    let grows = style.values().any(|(name, value)| {
        name.starts_with("flex")
            || name.starts_with("padding") && !value.split_whitespace().all(is_zero_length)
    });
    matches!(style.last(&["overflow"]), Some("hidden" | "clip"))
        && !grows
        && [
            ("height", "max-height", "min-height"),
            ("width", "max-width", "min-width"),
        ]
        .into_iter()
        .any(|(side, largest, smallest)| {
            (is_gone(side) || is_gone(largest))
                && (style.last(&[smallest]).is_none() || is_gone(smallest))
        })
}

/// Whether the message carries the picture itself.
fn is_carried(attributes: &[(String, String)]) -> bool {
    attribute(attributes, "src").is_some_and(|src| src.starts_with(PICTURE))
}

/// The width and height the HTML gives a picture, in CSS pixels.
pub(super) fn picture_size(attributes: &[(String, String)]) -> (Option<u32>, Option<u32>) {
    let style = attribute(attributes, "style")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let side = |wanted: &str| {
        declarations(&style)
            .find(|(name, _)| *name == wanted)
            .and_then(|(_, value)| css_px(value))
            .or_else(|| css_px(attribute(attributes, wanted)?))
            .filter(|px| *px >= 0.0)
            .map(|px| px.round() as u32)
    };
    (side("width"), side("height"))
}

/// The elements that only hold others.
fn is_wrapper(name: &str) -> bool {
    matches!(
        name,
        "div" | "section" | "article" | "main" | "center" | "span" | "font"
    )
}

/// What the text in an element takes from it, as CSS.
fn inherited_look(name: &str, attributes: &[(String, String)]) -> String {
    let mut look = String::new();
    let mut add = |name: &str, value: &str| {
        look.push_str(name);
        look.push(':');
        look.push_str(value);
        look.push(';');
    };
    if name == "font" {
        for (from, to) in [("color", "color"), ("face", "font-family")] {
            if let Some(value) = attribute(attributes, from) {
                add(to, value);
            }
        }
    }
    if let Some(direction) =
        attribute(attributes, "dir").filter(|dir| matches!(*dir, "ltr" | "rtl"))
    {
        add("direction", direction);
    }
    for (name, value) in attribute(attributes, "style")
        .into_iter()
        .flat_map(declarations)
    {
        let lower = name.to_ascii_lowercase();
        // One in `em` would count again for each element it's written on.
        let relative = lower.starts_with("font") && (value.contains("em") || value.contains('%'));
        if !relative
            && matches!(
                lower.as_str(),
                "color"
                    | "background"
                    | "background-color"
                    | "direction"
                    | "font"
                    | "font-family"
                    | "font-size"
                    | "font-style"
                    | "font-weight"
                    | "line-height"
                    | "text-align"
            )
        {
            add(&lower, value);
        }
    }
    look
}

/// `html` with the look that the elements around it gave it.
fn in_look(look: &str, html: &str) -> String {
    if look.is_empty() {
        return html.to_owned();
    }
    let mut whole = String::with_capacity(look.len() + html.len() + 24);
    push_start_tag(
        &mut whole,
        "div",
        [("style", block_style("div", look).as_str())],
    );
    whole.push_str(html);
    whole.push_str("</div>");
    whole
}

/// Takes out the quote the message ends with, if it holds what quoted lines can't: another
/// quote, a table or a picture. Comes with the look the elements around it gave it.
fn take_last_quote(nodes: &mut Vec<Node>, look: &mut String) -> Option<(Node, String)> {
    let last = nodes.iter().rposition(|node| !node.is_blank())?;
    if nodes[last].is("blockquote") {
        let Node::Element { children, .. } = &nodes[last] else {
            return None;
        };
        let more = |name: &str| matches!(name, "blockquote" | "table" | "img" | "hr");
        return children
            .iter()
            .any(|child| child.holds(&more))
            .then(|| (nodes.remove(last), std::mem::take(look)));
    }
    match &mut nodes[last] {
        Node::Element {
            name,
            attributes,
            children,
        } if is_wrapper(name) => {
            look.push_str(&inherited_look(name, attributes));
            take_last_quote(children, look)
        }
        _ => None,
    }
}

/// Takes apart the tables that only frame the whole message, one around the other.
fn unframe(nodes: &mut [Node]) {
    let mut shown = nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| !node.is_blank())
        .map(|(index, _)| index);
    let (Some(only), None) = (shown.next(), shown.next()) else {
        return;
    };
    let Node::Element {
        name,
        attributes,
        children,
    } = &mut nodes[only]
    else {
        return;
    };
    if is_wrapper(name) {
        unframe(children);
        return;
    }
    if name != "table"
        || attribute(attributes, "border").is_some_and(|border| !is_zero_length(border))
        || !is_one_column(children)
    {
        return;
    }
    let mut cells = Vec::new();
    take_cells(std::mem::take(children), &mut cells);
    unframe(&mut cells);
    let attributes = kept_in_block(attributes);
    nodes[only] = Node::Element {
        name: "div".into(),
        attributes,
        children: cells,
    };
}

/// The attributes a block has like a table or a cell, whose color goes into its style.
fn kept_in_block(attributes: &[(String, String)]) -> Vec<(String, String)> {
    let mut kept = attributes
        .iter()
        .filter(|(name, _)| matches!(name.as_str(), "align" | "dir"))
        .cloned()
        .collect::<Vec<_>>();
    let mut style = attribute(attributes, "bgcolor").map_or_else(String::new, |color| {
        format!("background-color:{};", legacy_color(color))
    });
    style.push_str(attribute(attributes, "style").unwrap_or_default());
    if !style.is_empty() {
        kept.push(("style".into(), style));
    }
    kept
}

/// Whether no row of a table's content has two cells that show something, or a header.
fn is_one_column(children: &[Node]) -> bool {
    children.iter().all(|child| match child {
        Node::Element { name, children, .. } => match name.as_str() {
            "tbody" | "thead" | "tfoot" => is_one_column(children),
            "tr" => {
                children.iter().filter(|cell| !cell.is_blank()).count() <= 1
                    && !children.iter().any(|cell| cell.is("th"))
            }
            "colgroup" | "col" => true,
            _ => child.is_blank(),
        },
        Node::Text(_) | Node::Lost(_) | Node::Faint(_) => child.is_blank(),
    })
}

fn take_cells(children: Vec<Node>, cells: &mut Vec<Node>) {
    for child in children {
        let Node::Element {
            name,
            attributes,
            children,
        } = child
        else {
            continue;
        };
        match name.as_str() {
            "td" => {
                let cell = Node::Element {
                    name: "div".into(),
                    attributes: kept_in_block(&attributes),
                    children,
                };
                if !cell.is_blank() {
                    cells.push(cell);
                }
            }
            _ => take_cells(children, cells),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rich_compose::{BOLD, RichComposeDocument};

    fn draft(html: &str) -> Draft {
        read(html, &CharacterStyle::default()).unwrap()
    }

    fn blocks(draft: &Draft) -> Vec<String> {
        draft
            .runs
            .iter()
            .filter_map(|run| run.style.layout())
            .map(|block| block.html.to_string())
            .collect()
    }

    #[test]
    fn a_table_is_kept_between_lines_to_write_on() {
        let table = "<table><tr><td>A</td><td>B</td></tr></table>";
        for (html, text) in [
            (table.to_owned(), "\n\u{fffc}\n"),
            (format!("<div>Hi</div>{table}"), "Hi\n\u{fffc}\n"),
            (format!("{table}<div>Bye</div>"), "\n\u{fffc}\nBye"),
            (
                format!("<div>Hi</div>{table}{table}<div>Bye</div>"),
                "Hi\n\u{fffc}\n\n\u{fffc}\nBye",
            ),
        ] {
            let draft = draft(&html);
            assert_eq!(draft.text, text, "{html}");
            assert_eq!(draft.runs.last().unwrap().range.end, text.len());
            for block in blocks(&draft) {
                assert!(block.contains("<td>A</td><td>B</td>"), "{block}");
            }
        }
    }

    #[test]
    fn tables_around_the_whole_message_are_taken_apart() {
        let inner = "<table><tr><td><p>Hello <b>Ben</b></p></td></tr>\
                     <tr><td><table><tr><td>1</td><td>2</td></tr></table></td></tr>\
                     <tr><td><p>Bye</p></td></tr></table>";
        let html = format!(
            "<div><center><table width=\"100%\"><tr><td>&nbsp;</td><td>{inner}</td></tr>\
             </table></center></div>"
        );
        let draft = draft(&html);
        assert_eq!(draft.text, "Hello Ben\n\n\u{fffc}\n\nBye");
        assert_eq!(blocks(&draft).len(), 1);
        assert!(
            draft
                .runs
                .iter()
                .any(|run| { run.style.marks == BOLD && &draft.text[run.range.clone()] == "Ben" })
        );
        // A table with a border is one, whatever it is around.
        let table = "<table border=\"1\"><tr><td>One</td></tr><tr><td>Two</td></tr></table>";
        assert_eq!(super::tests::draft(table).text, "\n\u{fffc}\n");
    }

    #[test]
    fn a_table_keeps_the_color_behind_it() {
        let html =
            "<table><tr style=\"background: #DCE6F5 none\"><td>A</td><td>B</td></tr></table>";
        let draft = draft(html);
        let block = blocks(&draft).remove(0);
        assert!(block.contains("background-color:#dce6f5"), "{block}");
        assert!(!draft.html.unwrap().contains("background-color"));
    }

    #[test]
    fn a_paragraph_with_only_a_picture_is_no_empty_line() {
        let html = "<p>One</p><p><img src=\"https://a.example/l.png\"></p><p>Two</p>\
                    <table><tr><td><p>&nbsp;</p></td><td>A</td></tr></table>";
        assert_eq!(draft(html).text, "One\n\n\u{fffc}\n\nTwo\n\n\u{fffc}\n");
        assert_eq!(
            draft("<p>One</p><p>&nbsp;</p><p>Two</p>").text,
            "One\n\nTwo"
        );
    }

    #[test]
    fn a_table_looks_as_what_is_around_it_made_it() {
        let html = "<div style=\"font-family:Georgia;color:#224466;margin:9px\">Hi\
                    <table><tr><td>A</td><td>B</td></tr></table></div>";
        let block = blocks(&draft(html)).remove(0);
        assert!(block.contains("font-family:Georgia"), "{block}");
        assert!(block.contains("color:#224466"), "{block}");
        assert!(!block.contains("margin"), "{block}");
    }

    #[test]
    fn pictures_on_the_web_keep_their_place_and_address() {
        let html = "<div>Logo <img src=\"https://a.example/l.png?x=1&amp;y=2\" alt=\"The &lt;logo&gt;\" \
                    width=\"120\" style=\"height:40px\"> here \
                    <img src=\"https://a.example/seen.gif\" width=\"1\" height=\"1\">\
                    <img src=\"https://a.example/hidden.gif\" style=\"display:none\">\
                    <img src=\"https://a.example/any.png\"></div>";
        let read = draft(html);
        assert_eq!(read.text, "Logo \u{fffc} here \u{fffc}");
        let own = read.html.unwrap();
        assert!(
            !own.contains("seen.gif") && !own.contains("hidden.gif"),
            "{own}"
        );

        let mut document = RichComposeDocument::default();
        document.load_read(read.text, read.runs);
        let sizes = document
            .images()
            .map(|image| image.shown_size())
            .collect::<Vec<_>>();
        assert_eq!(sizes, [(120, 40), (160, 80)]);
        let written = document.body_html().unwrap();
        assert!(
            written.contains(
                "<img src=\"https://a.example/l.png?x=1&amp;y=2\" \
                 alt=\"The &lt;logo&gt;\" width=\"120\" height=\"40\""
            ),
            "{written}"
        );
        assert!(
            written.contains("any.png\" alt=\"\" style=\"max-width:100%\">"),
            "{written}"
        );
        let text = document.plain_text();
        let mut again = RichComposeDocument::default();
        again.load_draft_html(&written, &text).unwrap();
        assert_eq!(again.body_html().unwrap(), written);
        // Nowhere but in a draft, where the rest comes without them.
        let mut elsewhere = RichComposeDocument::default();
        elsewhere.load_html(&written, &text).unwrap();
        assert_eq!(elsewhere.images().count(), 0);
        assert_eq!(elsewhere.text().trim(), "Logo  here");
    }

    #[test]
    fn pictures_on_the_web_in_a_table_show_as_boxes() {
        let html = "<table><tr><td><img src=\"https://a.example/l.png\" alt=\"Logo\" width=\"90\" \
                    height=\"30\"></td><td>B</td></tr></table>";
        let block = blocks(&draft(html)).remove(0);
        assert!(block.contains("https://a.example/l.png"), "{block}");
        let shown = crate::compose_paste::with_picture_boxes(&block);
        assert!(
            !shown.contains("<img") && !shown.contains("a.example"),
            "{shown}"
        );
        assert!(
            shown.contains("width:90px") && shown.contains(">Logo</span>"),
            "{shown}"
        );
    }

    #[test]
    fn hidden_text_is_left_out_and_the_html_with_it() {
        for hidden in [
            "<div style=\"display: none !important\">x</div>",
            "<div style=\"visibility:hidden\">x</div>",
            "<div style=\"font-size:0\">x</div>",
            "<div style=\"font-size:1px\"><span>x</span></div>",
            "<div style=\"opacity:0\">x</div>",
            "<div style=\"max-height:0;overflow:hidden\">x</div>",
            "<div style=\"position:absolute;left:-9999px\">x</div>",
            "<div style=\"display:block;display:none\">x</div>",
            "<div style=\"font:0/0 a\">x</div>",
            "<div style=\"font-size:0\"><b style=\"font-size:2em\">x</b></div>",
            "<div style=\"width:1px;height:1px;overflow:hidden;padding:0\">x</div>",
            "<span style=\"position:absolute;width:1px;height:1px;overflow:hidden\">x</span>",
            "<div style=\"text-indent:-9999px\">x</div>",
        ] {
            let read = draft(&format!("<div>Hello</div>{hidden}"));
            assert_eq!(read.text, "Hello", "{hidden}");
            assert!(read.html.is_none(), "{hidden}");
        }
        // The same in a table and in a quote that are kept.
        for hidden in [
            "<div style=\"font:0/0 a\">secret</div>",
            "<div style=\"width:1px;height:1px;overflow:hidden\">secret</div>",
            "<div style=\"color:transparent\">secret</div>",
            "<div style=\"color:rgba(20,20,20,0)\">secret</div>",
        ] {
            let table = format!("<table><tr><td>A</td><td>B</td><td>{hidden}</td></tr></table>");
            let read = draft(&table);
            assert!(!blocks(&read)[0].contains("secret"), "{}", blocks(&read)[0]);
            assert!(read.html.is_none(), "{hidden}");
            let read = draft(&format!("<div>Hi</div><blockquote>{table}</blockquote>"));
            let quote = read.quote.unwrap();
            assert!(!quote.html.contains("secret"), "{}", quote.html);
            assert!(!quote.plain.contains("secret"), "{}", quote.plain);
        }
        // Text of a size of its own inside shows, and nothing is hidden by what isn't text.
        // What isn't understood shows too, and so does what only some apps hide.
        for shown in [
            "<div style=\"mso-hide:all\">x</div>",
            "<div style=\"display:none;display:block\">x</div>",
            "<div style=\"visibility:hidden\"><span style=\"visibility:visible\">x</span></div>",
            "<div style=\"font-size:0\"><font size=\"3\">x</font></div>",
            "<div style=\"font-size:0\"><span style=\"font-size:calc(14px)\">x</span></div>",
            "<div style=\"color:white\"><a href=\"https://a.example/\">x</a></div>",
            "<div style=\"color:color(srgb 1 1 1)\">x</div>",
            "<div style=\"color:#fff;text-shadow:0 0 2px #000\">x</div>",
            "<div style=\"color:#fff;background:hsl(210,100%,20%)\">x</div>",
            "<div style=\"max-height:0;overflow:hidden\"></div><div>x</div>",
            "<div><span style=\"max-height:0;overflow:hidden\">x</span></div>",
            "<div style=\"width:1px;min-width:100%;overflow:hidden\">x</div>",
            "<div style=\"height:0;padding-bottom:20px;overflow:hidden\">x</div>",
            "<div style=\"height:0%;overflow:hidden\">x</div>",
            "<div style=\"font-size:0\"><span style=\"font-size:14px\">x</span></div>",
            "<div style=\"display:none\">\u{200b}&nbsp;\u{34f}</div><div>x</div>",
            "<div style=\"background-color:#102030;color:#ffffff\">x</div>",
        ] {
            let read = draft(&format!("<div>Hello</div>{shown}"));
            assert_eq!(read.text, "Hello\nx", "{shown}");
            assert!(read.html.is_some(), "{shown}");
            // And so does it in a table and in a quote that are kept.
            let table = format!("<table><tr><td>A</td><td>B</td><td>{shown}</td></tr></table>");
            let read = draft(&table);
            assert!(blocks(&read)[0].contains(">x<"), "{}", blocks(&read)[0]);
            let read = draft(&format!("<div>Hi</div><blockquote>{table}</blockquote>"));
            let quote = read.quote.unwrap();
            assert!(quote.html.contains(">x<"), "{}", quote.html);
            assert!(quote.plain.contains('x'), "{}", quote.plain);
        }
        // White on white can be read here, but not where the message goes.
        let read = draft("<div>Hello</div><div style=\"color:#fff\">x</div>");
        assert_eq!(read.text, "Hello\nx");
        assert!(read.html.is_none());
        let table = "<table><tr><td>A</td><td style=\"color:white\">x</td></tr></table>";
        let read = draft(table);
        assert!(!blocks(&read)[0].contains('x'), "{}", blocks(&read)[0]);
        assert!(read.html.is_none());
    }

    #[test]
    fn text_in_a_table_shows_whatever_is_not_understood() {
        let row = |attributes: &str| {
            format!("<table><tr {attributes}>x</td><td>B</td></tr></table>").replace("|", "><td ")
        };
        // The text of a cell is only cut to the width of its column.
        for (cell, kept) in [
            ("|style=\"max-width:0;overflow:hidden\"", "x</td>"),
            ("bgcolor=\"003366\"|style=\"color:#fff\"", "x</td>"),
            // Nothing says what is behind these, so the block gives them something to be read on.
            (
                "style=\"background:hsl(210,100%,20%)\"|style=\"color:#fff\"",
                "background-color:#ffffff\">x</span>",
            ),
            (
                "style=\"background-color:oklch(30% 0.1 250)\"|style=\"color:#fff\"",
                "background-color:#ffffff\">x</span>",
            ),
            (
                "style=\"background:url(cid:sky)\"|style=\"color:#fff\"",
                "background-color:#ffffff\">x</span>",
            ),
        ] {
            let read = draft(&row(cell));
            let block = blocks(&read).remove(0);
            assert!(block.contains(kept), "{block}");
            assert!(read.html.unwrap().contains("x</td>"), "{cell}");
        }
    }

    /// White text on white that a rule nobody read here may have put something behind.
    #[test]
    fn text_shows_when_a_color_behind_it_may_be_unread() {
        let row = "<table><tr class=\"head\" style=\"background:#fff\"><td style=\"color:#fff\">x\
                   </td><td>B</td></tr></table>";
        let read = |html: &str| {
            let read = draft(html);
            let shown = blocks(&read)[0].contains("background-color:#ffffff\">x</span>");
            assert_eq!(shown, read.html.is_some(), "{html:.200}");
            shown
        };
        for sheet in [
            "@media screen{.head{background:#036}}",
            "@supports (color:red){ .other{} .head{BACKGROUND-COLOR:#036} }",
            "@media all{.a:after{content:\"}\"} .head{background:#036}}",
            ".a:after{content:'/*'} @media all{.head{background:#036}} /* */",
            ".table{.head{background:#036}}",
            ".head:where(tr){background:#036}",
            "@media all{.head{b\\61 ckground:#036}}",
        ] {
            assert!(read(&format!("<style>{sheet}</style>{row}")), "{sheet}");
        }
        for sheet in [
            ".other{background:#036}",
            "a:hover{background:#036}",
            "@media print{.head{margin:0}}",
            "/* @media all{.head{background:#036}} */",
            "@font-face{font-family:a}",
        ] {
            assert!(!read(&format!("<style>{sheet}</style>{row}")), "{sheet}");
        }
        // What else can lay a color behind it.
        for other in [
            "<div style=\"position:absolute;background:#036\">C</div>",
            "<div style=\"box-shadow:inset 0 0 0 99px #036\">C</div>",
            "<table><col bgcolor=\"#003366\"><tr><td>C</td><td>D</td></tr></table>",
            "<table><colgroup style=\"background:#036\"></colgroup><tr><td>C</td><td>D</td></tr>\
             </table>",
            "<div style=\"margin:0 0 -40px;background:#036\">C</div>",
            "<div style=\"height:0\"><div style=\"background:#036\">C</div></div>",
            "<div style=\"max-height:0px;overflow:visible\"><b>C</b></div>",
        ] {
            assert!(read(&format!("{row}{other}")), "{other}");
        }
        // What moves or covers nothing.
        for other in [
            "",
            "<div style=\"margin:0 auto;text-indent:-.25in\">C</div>",
            "<hr style=\"height:0\">",
            "<table><tr><td style=\"height:0\">C</td><td>D</td></tr></table>",
        ] {
            assert!(!read(&format!("{row}{other}")), "{other}");
        }
        // The rules of a big message aren't copied onto its elements.
        let sheet = "<style>.head{background:#036}</style>";
        let many = "<i></i>".repeat(20_001);
        assert!(read(&format!("{sheet}{row}{many}")));
    }

    #[test]
    fn a_block_keeps_only_the_style_that_is_understood() {
        let style = |style: &str| block_style("div", style);
        for (given, kept) in [
            (
                "Font-Family:Georgia;color:#224466",
                "color:#224466;font-family:Georgia",
            ),
            ("color:rgba(0,0,0,.5)", "color:#808080"),
            ("color:hsl(0,0%,100%)", ""),
            ("color:red;color:lab(1 2 3)", ""),
            ("background:hsl(0,0%,0%)", ""),
            (
                "text-indent:-999px;margin:0 0 0 -5000px;margin-top:4px",
                "margin-top:4px",
            ),
            (
                "margin:0in 0in 8pt;padding:1em 2%",
                "margin:0in 0in 8pt;padding:1em 2%",
            ),
            (
                "height:2px;overflow:hidden",
                "min-height:2px;display:flow-root",
            ),
            (
                "width:0;max-width:600px",
                "max-width:600px;overflow-wrap:break-word",
            ),
            ("font-size:0.1vw", "font-size:16px"),
            ("font-size:9999px", "font-size:16px"),
            ("font:bold 12px/0 Arial", "font-size:16px"),
            ("font:bold 12px/1.5 Arial", "font:bold 12px/1.5 Arial"),
            ("font-size:1px;font-size:calc(14px)", "font-size:16px"),
            ("line-height:0;line-height:1.4", "line-height:1.4"),
            (
                "font:12px/150% Arial;line-height:115%",
                "font:12px/150% Arial;line-height:115%",
            ),
            ("white-space:nowrap", ""),
            ("text-decoration:line-through 40px #fff", ""),
            (
                "text-decoration:underline;text-decoration-thickness:4em",
                "text-decoration:underline",
            ),
            (
                "text-decoration:underline dotted #336699",
                "text-decoration:underline dotted #336699",
            ),
            (
                "text-decoration:underline rgb(1, 2, 3)",
                "text-decoration:underline rgb(1, 2, 3)",
            ),
            ("vertical-align:-900px", ""),
            ("display:table-column", ""),
            (
                "transform:scale(0);clip-path:circle(0);position:absolute;left:-900px",
                "",
            ),
            (
                "border:1px solid rgb(1, 2, 3)",
                "border:1px solid rgb(1, 2, 3)",
            ),
        ] {
            assert_eq!(style(given), kept, "{given}");
        }
        // A cell grows to what it holds, and a picture is cut off by nothing.
        assert_eq!(
            block_style("td", "width:1%;height:4px"),
            "width:1%;height:4px"
        );
        assert_eq!(
            block_style("img", "width:4px;height:4px"),
            "width:4px;height:4px"
        );
    }

    /// Whoever gets the message would load it, and nothing here shows that it's there.
    #[test]
    fn a_picture_on_the_web_behind_the_text_is_left_out() {
        let html = "<div style=\"background:#eeeeee url('https://a.example/a;b.png');margin:4px\">\
                    Hi</div><table background=\"https://a.example/c.png\"><tr>\
                    <td>A</td><td>B</td></tr></table>\
                    <blockquote style=\"background-image:url(//a.example/d.png)\">C\
                    <blockquote>D</blockquote></blockquote>";
        let read = draft(html);
        let own = read.html.unwrap();
        assert!(!own.contains("a.example"), "{own}");
        assert!(own.contains("background-color:#eeeeee;margin:4px"), "{own}");
        let quote = read.quote.unwrap().html;
        assert!(!quote.contains("a.example"), "{quote}");
        for address in [
            "'//a.example/e.png'",
            "&quot;//a.example/e.png&quot;",
            "\\68ttps://a.example/e.png",
        ] {
            let html = format!("<div style=\"background-image:url({address})\">Hi</div>");
            let own = draft(&html).html.unwrap();
            assert!(!own.contains("a.example"), "{own}");
        }
        // White text on it can't be read without it, so the message goes as it's shown.
        let read = draft(
            "<table background=\"https://a.example/c.png\"><tr style=\"color:#fff\">\
             <td>A</td><td>B</td></tr></table>",
        );
        assert!(read.html.is_none());
        assert!(blocks(&read)[0].contains("\">A</span>"));
    }

    #[test]
    fn a_quote_is_found_in_a_table_around_the_message() {
        let read = draft(
            "<table><tr><td><div>Yes</div><blockquote><table><tr><td>A</td><td>B</td></tr>\
             </table></blockquote></td></tr></table>",
        );
        assert_eq!(read.text, "Yes");
        assert_eq!(read.quote.unwrap().plain, "> A\tB");
    }

    #[test]
    fn quotes_at_the_end_stay_whole_when_lines_cannot_hold_them() {
        let picture =
            "<img src=\"https://a.example/p.png\" alt=\"Plan\" width=\"90\" height=\"30\">";
        for (inside, plain) in [
            ("A<blockquote>B</blockquote>".to_owned(), "> A\n>> B"),
            (
                "<table><tr><td>A</td><td>B</td></tr></table>".to_owned(),
                "> A\tB",
            ),
            (format!("A {picture}"), "> A [image: Plan]"),
        ] {
            let html = format!("<div>Yes<div><blockquote>{inside}</blockquote></div><br></div>");
            let read = draft(&html);
            assert_eq!(read.text, "Yes", "{html}");
            let quote = read.quote.unwrap();
            assert_eq!(quote.plain, plain);
            assert!(quote.html.contains("<blockquote>"), "{}", quote.html);
        }
        // White text on white goes out in neither.
        let read = draft(
            "<div>Yes</div><blockquote>A<span style=\"color:#fff\">x</span>\
             <blockquote>B</blockquote></blockquote>",
        );
        let quote = read.quote.unwrap();
        assert_eq!(quote.plain, "> A\n>> B");
        assert!(!quote.html.contains('x'), "{}", quote.html);
        // Quoted lines hold the others.
        let read = draft("<div>Yes</div><blockquote>A<br><b>B</b></blockquote>");
        assert!(read.quote.is_none());
        assert_eq!(read.text, "Yes\n│ A\n│ B");
    }

    #[test]
    fn a_quote_inside_the_text_keeps_the_marks_of_the_one_in_it() {
        let read = draft(
            "<blockquote>A<blockquote>B<blockquote>C</blockquote></blockquote></blockquote>\
             <div>Yes</div>",
        );
        assert!(read.quote.is_none());
        assert_eq!(read.text, "│ A\n│ > B\n│ >> C\nYes");
        let mut document = RichComposeDocument::default();
        document.load_read(read.text, read.runs);
        assert_eq!(
            crate::rich_compose::with_plain_text_quotes(&document.plain_text()),
            "> A\n>> B\n>>> C\nYes"
        );
    }

    #[test]
    fn pictures_in_the_draft_come_back_whole() {
        let picture = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let html = format!(
            "<p>A <img src=\"{picture}\" alt=\"Dot\" width=\"40\"> cid:flectar-picture-9 \
             data:image/png</p><blockquote>data:image/gif<hr></blockquote>"
        );
        let (short, pictures) = take_pictures(&html);
        assert!(!short.contains("base64"), "{short}");
        assert_eq!(pictures.put_back(&short), html);
        let read = draft(&html);
        assert!(read.html.unwrap().contains(picture));
        assert_eq!(read.text, "A \u{fffc} cid:flectar-picture-9 data:image/png");
        assert_eq!(read.quote.unwrap().plain, "> data:image/gif");
        let image = read.runs.iter().find_map(|run| run.style.image()).unwrap();
        assert_eq!(image.shown_size(), (40, 40));
    }
}
