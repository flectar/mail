//! Whether the reader shows a quote just as it shows the message quoted.
//!
//! The engine works out the styles and the boxes of both messages as it does
//! for the reader, without laying them out, and one function reads both. It
//! doesn't ask what a value does. Each property whose final value isn't the
//! usual one has to have the same in both, at the same words: for the words and
//! for the block whose lines they stand in, and for each element that does
//! something of its own, be it by its style, its background or its name.
//! [`is_harmless`] has the only exceptions, and what isn't known counts. In
//! doubt the quote stays open.
//!
//! It runs on the threads of the search, never on the one that draws.

use super::text::{MessageText, Visit, body, tag};
use crate::email_document::ScannedHtml;
use crate::message_appearance::{
    AppearanceDocument, EmailAppearance, composite, contrast, neutral,
};
use blitz_dom::util::{Color, ToColorColor};
use blitz_dom::{BaseDocument, DocumentConfig, LocalName, Node, NodeId};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use flectar_mail_core::link_safety::unwrapped;
use flectar_mail_core::repeated_text::{
    Candidate, SameWords, Written, is_block, is_inline, is_picture, same_words,
};
use parley::fontique::Collection;
use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use style::computed_values::{direction::T as Direction, unicode_bidi::T as UnicodeBidi};
use style::properties::{ComputedValues, LonghandId, NonCustomPropertyId, style_structs};
use style::servo_arc::Arc as StyleArc;
use style_traits::ToCss;
use unicode_bidi::{BidiClass, bidi_class, get_base_direction};

/// Text of these sizes, in pixels, reads the same. Smaller text is easily
/// overlooked, and larger text can leave the page.
const TEXT_SIZES: RangeInclusive<f32> = 9.0..=100.0;
/// Lines of these heights, by the size of their text, stay apart, and close
/// enough to be read as one text.
const LINE_HEIGHTS: RangeInclusive<f32> = 0.9..=5.0;
/// Room beyond this at a side, in pixels, can put text where nobody looks.
const MOST_ROOM: f32 = 300.0;
/// So can more than this between two lines of words.
const MOST_ROOM_DOWN: f32 = 600.0;
/// The lines of text without a height of their own, by its size.
const USUAL_LINE: f32 = 1.2;
/// So much room at the side, in pixels, shows that a quote is set in.
const LEAST_INSET: f32 = 4.0;
/// So many spaces in a line set columns.
const COLUMN_SPACES: usize = 3;
/// A line at the side with this contrast can be seen.
const LEAST_LINE_CONTRAST: f32 = 1.05;
/// Text with less contrast than this isn't seen. All that is meant to be read
/// has more than twice as much (WCAG 2.2, 1.4.3).
const LEAST_CONTRAST: f32 = 1.5;
/// A quote whose comparison takes longer shows whole.
const LONGEST: Duration = Duration::from_secs(1);

/// When a comparison ends without a result.
struct Limit<'a> {
    stopped: &'a AtomicBool,
    until: Instant,
}

impl Limit<'_> {
    fn is_over(&self) -> bool {
        self.stopped.load(Ordering::Relaxed) || Instant::now() > self.until
    }

    /// `alike`, unless it is false only for want of time.
    fn answer(&self, alike: bool) -> Option<bool> {
        (alike || !self.is_over()).then_some(alike)
    }
}

/// Whether the reply shows the words it ends with as the earlier message
/// does, in the sender's colors and in those of `appearance`. None where that
/// takes too long, or once `stopped` is set.
pub(crate) fn shows_alike(
    candidate: &Candidate,
    appearance: EmailAppearance,
    stopped: &AtomicBool,
) -> Option<bool> {
    let html = |written| match written {
        Written::Html(html) => String::from(html),
        Written::Text(text) => crate::plain_text_view::compared_document(text),
    };
    let (Some(reply), Some(earlier)) = (candidate.reply(), candidate.earlier()) else {
        return Some(false);
    };
    let limit = Limit {
        stopped,
        until: Instant::now() + LONGEST,
    };
    let alike = alike(
        &html(reply),
        &html(earlier),
        &candidate.end,
        candidate.plain,
        appearance,
        &limit,
    );
    limit.answer(alike)
}

fn alike(
    reply: &str,
    earlier: &str,
    end: &str,
    plain: bool,
    appearance: EmailAppearance,
    limit: &Limit<'_>,
) -> bool {
    // First in the sender's colors, then as the reader adapts them, which can
    // make more of a difference than the sender's colors have.
    [None, Some(appearance)].into_iter().all(|look| {
        let read = |html: &str| {
            let document = styled(html, look, limit)?;
            let read = Reading::of(&document, look, limit)?;
            Some((document, read))
        };
        let shown = || {
            let ((document, reply), (_, earlier)) = (read(reply)?, read(earlier)?);
            let start = reply.text.as_str().strip_suffix(end)?.len();
            let same = same_words(reply.text.compared(), start, earlier.text.compared())?;
            let nodes = reply.text.nodes_of_end(&document, body(&document)?, end)?;
            let quote = reply.end(&nodes, &same)?;
            Some((quote, earlier.quoted(&same)?))
        };
        shown().is_some_and(|(mut quote, mut earlier)| {
            if plain {
                quote.retain_mut(as_plain_text);
                earlier.retain_mut(as_plain_text);
            }
            each_look_once(&mut quote);
            each_look_once(&mut earlier);
            quote == earlier && !limit.is_over()
        })
    })
}

/// The document of a message as the reader makes it, with its styles worked
/// out and no pictures. None for one that the reader shows in another way, or
/// not the same at each size of the window.
fn styled(html: &str, look: Option<EmailAppearance>, limit: &Limit<'_>) -> Option<HtmlDocument> {
    let html = ScannedHtml::new(html);
    let (html, None) = html.bounded() else {
        return None;
    };
    let (width, height) = (
        crate::renderer::INITIAL_WIDTH,
        crate::renderer::INITIAL_HEIGHT,
    );
    let scheme = look.map_or(ColorScheme::Light, EmailAppearance::scheme);
    let mut document = HtmlDocument::from_html(
        &crate::renderer::html_parser_input(&html),
        DocumentConfig {
            viewport: Some(Viewport::new(width, height, 1.0, scheme)),
            ua_stylesheets: crate::renderer::email_user_agent_sheets(),
            // Nothing is laid out, and looking up the system's fonts is slow.
            font_ctx: Some(crate::renderer::font_context_without_system_fonts()),
            ..DocumentConfig::default()
        },
    );
    crate::renderer::count_nodes(&document)?;
    let mut conditional = false;
    document.visit(|_, node| {
        conditional |= tag(node) == "style"
            && node.children.iter().any(|&child| {
                let text = document.get_node(child).and_then(Node::text_data);
                text.is_some_and(|sheet| has_conditions(&sheet.content))
            });
    });
    if conditional || limit.is_over() {
        return None;
    }
    document.resolve_stylist(0.0);
    if let Some(look) = look
        && !look.original
        && !limit.is_over()
        && AppearanceDocument::new(look).adapt_styles(&mut document)
    {
        document.resolve_stylist(0.0);
    }
    // A size in parts of the window holds for one window only.
    if document.stylist_device().used_viewport_size() || limit.is_over() {
        return None;
    }
    // Gives each text that the engine puts into a line its place there, without
    // setting the lines (`Reading::text`).
    document.resolve_layout_children();
    Some(document)
}

/// Whether a style sheet has rules that hold only at times, as `@media` does,
/// or any that isn't known to be harmless: `@font-face`, as the reader loads
/// no fonts from messages, and the rules for printed pages and for lists.
fn has_conditions(sheet: &str) -> bool {
    sheet.match_indices('@').any(|(at, _)| {
        // No rule begins right after these. Some fonts have an "@" there.
        let named = sheet[..at].ends_with(['"', '\'', '\\']);
        let name: String = sheet[at + 1..]
            .chars()
            .take_while(|&c| c.is_ascii_alphanumeric() || c == '-' || c == '\\')
            .collect();
        !named
            && !["font-face", "page", "list"]
                .iter()
                .any(|harmless| name.eq_ignore_ascii_case(harmless))
    })
}

/// What is read at a place of a message. First the place is where the words
/// before it end, and for what is compared the number of the word that the two
/// messages have in common, with the place in that word.
#[derive(Clone, Debug, PartialEq)]
enum Shown<At = usize> {
    /// Words begin, or go on in another look.
    Words(At, Look),
    /// An element with what it does to those up to the second place, and the
    /// color of the sign that it draws.
    Element(At, At, String, Option<[u8; 3]>),
    /// Someone else's words, up to the second place, and whether one sees that
    /// they are set in.
    Quote(At, At, bool),
    /// A line stands beside these words, as beside a quote.
    Beside(At, At),
    /// These words are set in, which can look like a quote beside one.
    SetIn(At, At),
    /// A link up to the second place, with its address.
    Link(At, At, String),
    /// The first words of a line. Where anything goes from right to left it
    /// decides the order of the numbers and signs, and elsewhere it is no
    /// matter.
    Line(At),
    /// What can't be compared.
    Unknown,
}

/// How words look.
#[derive(Clone, Debug, PartialEq)]
struct Look {
    /// The inherited values that aren't the usual ones, of the words and of
    /// the block that sets their lines.
    values: [Rc<str>; 2],
    /// Whether a line goes through the text and under it, with its color
    /// where that isn't the text's.
    lines: [Option<Option<[u8; 3]>>; 2],
    /// Whether the lines begin at the right.
    rtl: bool,
    /// None in a link, and for the color of the whole quote. Programs give
    /// both a color of their own.
    color: Option<[u8; 3]>,
}

/// A line under or through text.
#[derive(Clone, Copy, Default)]
struct Line {
    /// The color of the element that sets it.
    color: Option<[u8; 3]>,
    /// A block sets it, or something around one. The engine draws none then,
    /// or not always.
    outside: bool,
}

/// What an element passes on to those in it beside its inherited values.
#[derive(Clone)]
struct Around {
    /// Through the text, and under it.
    lines: [Line; 2],
    linked: bool,
    /// The inherited values of the block around.
    block: Rc<str>,
    /// The lines of the block around begin at the right.
    rtl: bool,
    /// The color behind the text.
    behind: Color,
    /// Its children stand beside each other.
    in_row: bool,
    /// The table around has only one cell, so it moves nothing.
    one_cell: bool,
    /// The height of a line without words.
    line: f32,
    /// How far in all of this sets the text, from the left and the right.
    set_in: [f32; 2],
    /// The same where the lines begin, since a quote began or a block was last
    /// read as set in.
    inset: f32,
    /// Nothing in it shows.
    hidden: bool,
}

/// The values of a style that aren't the usual ones.
#[derive(Default)]
struct Unusual {
    inherited: Rc<str>,
    own: Rc<str>,
    /// The room it takes at the left, the right, the top and the bottom.
    room: [f32; 4],
    /// Text can't be compared under it.
    unknown: bool,
    /// Nor under this, where it holds text ([`has_own_size`]).
    own_size: bool,
}

/// An element that is open.
struct Open {
    place: usize,
    around: Around,
    /// Where the words before it end.
    from: usize,
    /// What it does among what is shown.
    shown: Range<usize>,
    /// It ends the line, with this room below.
    ends_line: Option<f32>,
}

struct Reading<'a> {
    document: &'a BaseDocument,
    limit: &'a Limit<'a>,
    fonts: Fonts,
    /// With the place of the node.
    shown: Vec<(usize, Shown)>,
    open: Vec<Open>,
    /// By the address of the style, which many elements share.
    styles: HashMap<usize, Rc<Unusual>>,
    /// The spaces since the last letter, in this line.
    spaces: usize,
    line_has_text: bool,
    /// The room since the last line of words.
    down: f32,
}

/// A message that was read.
struct Read {
    text: MessageText,
    /// With the place of the node.
    shown: Vec<(usize, Shown)>,
}

impl Read {
    /// What a reply shows of the quote that it ends with, in `nodes`.
    fn end(mut self, nodes: &[NodeId], same: &SameWords) -> Option<Vec<Shown<Place>>> {
        let places = self.text.places(nodes);
        let first = places.first()?.start;
        // What is in those nodes, and the elements around them.
        let text = &self.text;
        self.shown.retain(|&(place, _)| {
            let after = places.partition_point(|nodes| nodes.end <= place);
            places
                .get(after)
                .is_some_and(|nodes| nodes.contains(&place))
                || place < first && first < text.after(place)
        });
        self.compared(&same.quote, true)
    }

    /// What the earlier message shows of the words quoted.
    fn quoted(self, same: &SameWords) -> Option<Vec<Shown<Place>>> {
        self.compared(&same.earlier, same.is_whole())
    }

    /// `whole` says that nothing of the message is new to the other one.
    fn compared(self, words: &[Range<usize>], whole: bool) -> Option<Vec<Shown<Place>>> {
        let written = self.text.as_str();
        let mut shown: Vec<Shown> = self.shown.into_iter().map(|(_, shown)| shown).collect();
        // By the words that are the same in both messages, not by how each has
        // them written, so that two addresses never pass for one.
        shown.retain(|shown| match shown {
            Shown::Link(from, to, address) => !is_address(&written[*from..*to], address),
            _ => true,
        });
        let turned = |shown: &Shown| match shown {
            Shown::Words(_, look) => look.rtl,
            Shown::Element(_, _, does, _) => does.contains("direction:rtl"),
            _ => false,
        };
        let said = &written[words.first()?.start..words.last()?.end];
        if !said.contains(turns) && !shown.iter().any(turned) {
            shown.retain(|shown| !matches!(shown, Shown::Line(_)));
        }
        compared(shown, words, whole)
    }
}

impl<'a> Reading<'a> {
    /// Reads all of a message. None where that takes too long.
    fn of(
        document: &'a BaseDocument,
        look: Option<EmailAppearance>,
        limit: &'a Limit<'a>,
    ) -> Option<Read> {
        let mut reading = Self {
            document,
            limit,
            fonts: Fonts::of_system(),
            shown: Vec::new(),
            open: vec![Open {
                around: Around {
                    lines: Default::default(),
                    linked: false,
                    block: Rc::default(),
                    rtl: false,
                    behind: look.map_or(Color::WHITE, EmailAppearance::canvas),
                    in_row: false,
                    one_cell: false,
                    line: 0.0,
                    set_in: [0.0; 2],
                    inset: 0.0,
                    hidden: false,
                },
                place: 0,
                from: 0,
                shown: 0..0,
                ends_line: None,
            }],
            styles: HashMap::new(),
            spaces: 0,
            line_has_text: false,
            down: 0.0,
        };
        let body = body(document)?;
        let html = document.get_node(body)?.parent?;
        reading.open(0, html, document.get_node(html)?, 0);
        let text = MessageText::of(document, body, &mut reading);
        reading.close(text.as_str().len());
        (!limit.is_over()).then_some(Read {
            text,
            shown: reading.shown,
        })
    }

    fn around(&self) -> &Around {
        // The outermost is never closed.
        &self.open[self.open.len() - 1].around
    }

    fn show(&mut self, place: usize, shown: Shown) {
        self.shown.push((place, shown));
    }

    fn end_line(&mut self) {
        self.spaces = 0;
        self.line_has_text = false;
    }

    /// What an element does by its name and attributes, beside its style.
    fn by_name(&self, node: &Node, does: &mut String) {
        let name = tag(node);
        let attribute = |name: &str| node.data.attr(LocalName::from(name));
        let mut add = |what: &str, value: &str| add(does, what, value);
        for span in ["colspan", "rowspan", "span"] {
            if let Some(value) = attribute(span).filter(|value| value.trim() != "1") {
                add(span, value);
            }
        }
        match name {
            "hr" => add("rule", ""),
            "li" => {
                if let Some(value) = attribute("value") {
                    add("value", value);
                }
            }
            "details" => {
                let open = attribute("open").map_or("no", |_| "yes");
                add("open", open);
            }
            _ => {}
        }
        // The engine numbers the items among an element's children anew.
        if node.children.iter().any(|&child| self.is_item(child)) {
            let start = attribute("start").filter(|start| name == "ol" && start.trim() != "1");
            add("items from", start.unwrap_or_default());
            if name == "ol" && attribute("reversed").is_some() {
                add("reversed", "");
            }
        }
    }

    fn is_item(&self, id: NodeId) -> bool {
        self.document.get_node(id).is_some_and(|node| {
            let style = node.primary_styles();
            style.is_some_and(|style| is_item(node, &style))
        })
    }

    /// How many cells a table has, without those of tables in it.
    fn cells(&self, table: NodeId) -> usize {
        let mut cells = 0;
        let mut left = vec![table];
        while let Some(node) = left.pop().and_then(|id| self.document.get_node(id)) {
            for &child in &node.children {
                let child_node = self.document.get_node(child);
                // Text of its own gets a cell around it.
                if child_node
                    .and_then(Node::text_data)
                    .is_some_and(|text| !text.content.trim().is_empty())
                {
                    cells += 1;
                }
                let display = child_node
                    .and_then(Node::primary_styles)
                    .map(|style| style.clone_display().to_css_string());
                match display.as_deref() {
                    Some("table-row" | "table-row-group") => left.push(child),
                    Some("table-column" | "table-column-group" | "none") | None => {}
                    Some(_) => cells += 1,
                }
            }
        }
        cells
    }

    /// Whether a style sheet puts text before or after an element's own.
    fn has_generated_content(&self, node: &Node) -> bool {
        let Some(data) = node.try_stylo_element_data().and_then(|data| data.get()) else {
            return false;
        };
        data.styles
            .pseudos
            .as_array()
            .iter()
            .flatten()
            .any(|style| {
                !matches!(
                    value_of(style, LonghandId::Content).as_str(),
                    "none" | "normal"
                )
            })
    }

    /// Whether the lines of a block begin at the right. None where each line of
    /// it, or each part, has a side of its own.
    fn is_rtl(&self, node: &Node, style: &ComputedValues) -> Option<bool> {
        if style.clone_unicode_bidi() != UnicodeBidi::Plaintext {
            return Some(style.clone_direction() == Direction::Rtl);
        }
        // Its first letter tells, but not one in an element that stands apart.
        let mut words = String::new();
        let mut breaks = false;
        let mut left: Vec<NodeId> = node.children.iter().rev().copied().collect();
        while let Some(node) = left.pop().and_then(|id| self.document.get_node(id)) {
            if let Some(text) = node.text_data() {
                words.push_str(&text.content);
            } else if tag(node) == "br" {
                breaks = true;
            } else if let Some(style) = node.primary_styles() {
                if !style.clone_display().is_inline_flow()
                    || style.clone_unicode_bidi() != UnicodeBidi::Normal
                {
                    return None;
                }
                left.extend(node.children.iter().rev());
            }
        }
        let words = words.trim();
        let kept = style.clone_white_space_collapse().to_css_string() != "collapse";
        if !words.is_empty() && (breaks || kept && words.contains('\n')) {
            return None;
        }
        let words: String = words.split_whitespace().collect::<Vec<_>>().join(" ");
        Some(get_base_direction(words.as_str()) == unicode_bidi::Direction::Rtl)
    }

    fn unusual(&mut self, style: &StyleArc<ComputedValues>) -> Rc<Unusual> {
        let values: &ComputedValues = style;
        let fonts = &mut self.fonts;
        Rc::clone(
            self.styles
                .entry(std::ptr::from_ref(values).addr())
                .or_insert_with(|| Rc::new(Unusual::of(values, fonts))),
        )
    }
}

impl Visit for Reading<'_> {
    fn open(&mut self, place: usize, id: NodeId, node: &Node, at: usize) {
        let mut around = self.around().clone();
        let first = self.shown.len();
        around.hidden |= self.limit.is_over();
        let style = node.primary_styles().filter(|_| !around.hidden);
        let display = style.as_ref().map(|style| style.clone_display());
        let (Some(style), Some(display)) = (style, display.filter(|display| !display.is_none()))
        else {
            around.hidden = true;
            self.open.push(Open {
                around,
                place,
                from: at,
                shown: first..first,
                ends_line: None,
            });
            return;
        };
        let name = tag(node);
        let attribute = |name: &str| node.data.attr(LocalName::from(name));
        let values = self.unusual(&style);
        let inline = display.is_inline_flow();
        let page = matches!(name, "html" | "body");
        // These hold no text that their size could cut off.
        let mut unknown = values.unknown
            || values.own_size && !matches!(name, "hr" | "img")
            // One that is only named here can be any (`Core`).
            || is_picture(name) && name != "img"
            || !(is_inline(name) || is_block(name) || page)
            // Of a group only one is open.
            || name == "details" && attribute("name").is_some()
            || self.has_generated_content(node);

        let mut does = values.own.to_string();
        if name == "img" {
            // The same picture says the same in any size.
            let sizes = [
                "width:",
                "height:",
                "max-width:",
                "max-height:",
                "aspect-ratio:",
            ];
            let is_size = |value: &str| sizes.iter().any(|size| value.starts_with(size));
            does = does
                .split_inclusive(';')
                .filter(|value| !is_size(value))
                .collect();
        }
        let shown_as = display.to_css_string();
        let (in_row, in_one_cell) = (around.in_row, around.one_cell);
        around.in_row = false;
        around.one_cell &= matches!(shown_as.as_str(), "table-row" | "table-row-group");
        let direction = || style.clone_direction().to_css_string();
        let rtl = self.is_rtl(node, &style).filter(|_| !inline);
        unknown |= !inline && rtl.is_none();
        if inline && style.clone_unicode_bidi() != UnicodeBidi::Normal {
            add(&mut does, "direction", &direction());
        }
        // The words are read by the element's name.
        let renamed = inline != is_inline(name) && name != "br";
        let mut sign = None;
        match shown_as.as_str() {
            "table-row" | "table-cell" if !in_one_cell => add(&mut does, "display", &shown_as),
            "block" | "inline" | "table-row" | "table-cell" | "table-row-group"
            | "table-column" | "table-column-group" => {
                if renamed {
                    add(&mut does, "display", &shown_as);
                }
            }
            "table" => {
                if renamed {
                    add(&mut does, "display", &shown_as);
                }
                around.one_cell = self.cells(id) <= 1;
                if !around.one_cell {
                    add(&mut does, "columns", &direction());
                }
            }
            "list-item" if is_item(node, &style) => {
                let kind = marker(&style.clone_list_style_type().to_css_string());
                add(&mut does, "item", &kind);
                add(&mut does, "direction", &direction());
                let color = style.clone_color().as_color_color();
                unknown |= kind != "none" && !is_seen(color, around.behind);
                sign = Some(rgb(color));
            }
            other => {
                add(&mut does, "display", other);
                around.in_row = other.contains("flex") || other.contains("grid");
                if around.in_row {
                    add(&mut does, "columns", &direction());
                }
            }
        }
        if in_row {
            add(&mut does, "part", "");
        }
        self.by_name(node, &mut does);
        let link = attribute("href").filter(|_| name == "a").map(address);
        around.linked |= link.is_some();

        let color = style.clone_color();
        let background = style.clone_background_color().resolve_to_absolute(&color);
        let behind = composite(background.as_color_color(), around.behind);
        if rgb(behind) != rgb(around.behind) {
            around.behind = behind;
            if !page {
                add(&mut does, "behind", &format!("{:?}", rgb(behind)));
            }
        }
        // What acts on a line of text is read with the words in it.
        if !does.is_empty() && !inline {
            does.push_str(&values.inherited);
        }
        let set = style.clone_text_decoration_line().to_css_string();
        let line_color = style
            .clone_text_decoration_color()
            .resolve_to_absolute(&color);
        for (line, name) in around.lines.iter_mut().zip(["line-through", "underline"]) {
            line.outside |= !inline && line.color.is_some();
            if set.contains(name) {
                line.color = Some(rgb(line_color.as_color_color()));
                line.outside = !inline;
            }
        }

        let [left, right, top, bottom] = values.room;
        for (all, own) in around.set_in.iter_mut().zip([left, right]) {
            *all += own;
            unknown |= *all > MOST_ROOM;
        }
        around.line = if inline { around.line } else { 0.0 }.max(line_height(&style));
        if !inline {
            around.block = Rc::clone(&values.inherited);
            around.rtl = rtl.unwrap_or_default();
            self.down += top;
            self.end_line();
        }
        if name == "br" {
            self.down += around.line;
            self.end_line();
        }
        let line = side_line(&style, around.rtl, around.behind);
        let inset = values.room[usize::from(around.rtl)];
        if unknown {
            self.show(place, Shown::Unknown);
        }
        if name == "blockquote" {
            around.inset = 0.0;
            let seen = inset >= LEAST_INSET || line >= LEAST_CONTRAST;
            self.show(place, Shown::Quote(at, at, seen));
        } else if !inline && !page && name != "hr" {
            if line >= LEAST_LINE_CONTRAST {
                self.show(place, Shown::Beside(at, at));
            }
            around.inset += inset;
            if around.inset >= LEAST_INSET {
                around.inset = 0.0;
                self.show(place, Shown::SetIn(at, at));
            }
        }
        if let Some(link) = link {
            self.show(place, Shown::Link(at, at, link));
        }
        if !does.is_empty() {
            self.show(place, Shown::Element(at, at, does, sign));
        }
        self.open.push(Open {
            around,
            place,
            from: at,
            shown: first..self.shown.len(),
            ends_line: (!inline).then_some(bottom),
        });
    }

    fn close(&mut self, at: usize) {
        let Some(closed) = self.open.pop() else {
            return;
        };
        for (_, shown) in &mut self.shown[closed.shown] {
            match shown {
                Shown::Element(_, to, ..)
                | Shown::Quote(_, to, _)
                | Shown::Beside(_, to)
                | Shown::SetIn(_, to)
                | Shown::Link(_, to, _) => *to = at,
                Shown::Words(..) | Shown::Line(_) | Shown::Unknown => {}
            }
        }
        if let Some(bottom) = closed.ends_line {
            self.down += bottom;
            self.end_line();
        }
        // Words that nobody sees were read.
        if closed.around.hidden && at > closed.from {
            self.show(closed.place, Shown::Unknown);
        }
    }

    fn left_out(&mut self, place: usize, node: &Node) {
        let style = node.primary_styles();
        if !self.around().hidden && style.is_some_and(|style| !style.clone_display().is_none()) {
            self.show(place, Shown::Unknown);
        }
    }

    fn text(&mut self, place: usize, node: &Node, line: &str, word: Option<usize>) {
        let parent = node.parent.and_then(|id| self.document.get_node(id));
        let style = parent.and_then(Node::primary_styles);
        let Some(style) = style.filter(|_| !self.around().hidden) else {
            return;
        };
        let kept = style.clone_white_space_collapse().to_css_string() != "collapse";
        let begins = !self.line_has_text;
        let mut letters = 0;
        for c in line.chars() {
            match c {
                '\t' if kept => self.spaces += COLUMN_SPACES,
                ' ' if !kept => self.spaces = self.spaces.max(1),
                c if c.is_whitespace() && (kept || !c.is_ascii_whitespace()) => self.spaces += 1,
                c if c.is_whitespace() => {}
                _ => {
                    if self.spaces >= COLUMN_SPACES {
                        // They can put a number under another heading, so in
                        // a line all of them count, with where they stand and
                        // whether each letter is as wide.
                        let columns = if self.line_has_text {
                            let wide = is_monospaced(&style);
                            format!("spaces:{} after {letters} {wide}", self.spaces)
                        } else {
                            format!("spaces:{}", self.spaces / COLUMN_SPACES)
                        };
                        self.show(
                            place,
                            word.map_or(Shown::Unknown, |at| Shown::Element(at, at, columns, None)),
                        );
                    }
                    self.spaces = 0;
                    self.line_has_text = true;
                    letters += 1;
                }
            }
        }
        if let Some(at) = word {
            let values = self.unusual(&style);
            let around = self.around();
            let color = style.clone_color().as_color_color();
            let [through, under] = around.lines;
            // Links have a line of their own.
            let under = if around.linked {
                Line::default()
            } else {
                under
            };
            // The engine leaves some text out, as it does with text that stands
            // in a table and in no cell.
            let unknown = node.layout_parent.get().is_none()
                || !is_seen(color, around.behind)
                || through.outside
                || under.outside
                || self.down > MOST_ROOM_DOWN;
            let look = Look {
                values: [Rc::clone(&values.inherited), Rc::clone(&around.block)],
                rtl: around.rtl,
                lines: [through, under]
                    .map(|line| line.color.map(|line| (line != rgb(color)).then_some(line))),
                color: (!around.linked).then(|| rgb(color)),
            };
            if unknown {
                self.show(place, Shown::Unknown);
            }
            if begins {
                self.show(place, Shown::Line(at));
            }
            self.show(place, Shown::Words(at, look));
            self.down = 0.0;
        } else if line.contains(|c: char| !c.is_ascii_whitespace()) {
            self.down += self.around().line;
        }
        if kept && line.ends_with('\n') {
            self.down += self.around().line;
            self.end_line();
        }
    }
}

/// The number of a word, and a place in it.
type Place = (usize, usize);

/// What is read of `words`, if that can be compared. `whole` says that the
/// message has nothing else that is new to the other one.
fn compared(shown: Vec<Shown>, words: &[Range<usize>], whole: bool) -> Option<Vec<Shown<Place>>> {
    let range = words.first()?.start..words.last()?.end;
    let all = ((0, 0), (words.len(), 0));
    // What stands between two of the words counts with the next one.
    let place = |at: usize| {
        let begun = words.partition_point(|word| word.start <= at);
        match begun.checked_sub(1) {
            Some(last) if at < words[last].end => (last, at - words[last].start),
            _ => (begun, 0),
        }
    };
    // Whether it holds only what the other message hasn't, as an address.
    let is_beside = |from: usize, to: usize| from < to && place(from) == place(to);
    let is_outside = |from: usize, to: usize| from >= range.end || to <= range.start && from < to;
    let mut read: Vec<Shown<Place>> = Vec::new();
    for shown in shown {
        let shown = match shown {
            Shown::Unknown => return None,
            Shown::Words(at, look) if at < range.end => {
                let at = place(at);
                // The words that the other message hasn't stand before these.
                read.retain(|shown| !matches!(shown, Shown::Words(before, _) if *before == at));
                Shown::Words(at, look)
            }
            Shown::Line(at) if at < range.end => {
                let at = place(at);
                if read.contains(&Shown::Line(at)) {
                    continue;
                }
                Shown::Line(at)
            }
            Shown::Words(..) | Shown::Line(_) => continue,
            // What else the earlier message has can still act on it.
            Shown::Element(from, to, ..) if !whole && is_outside(from, to) => return None,
            Shown::Quote(from, to, _)
            | Shown::Beside(from, to)
            | Shown::SetIn(from, to)
            | Shown::Link(from, to, _)
                if !whole && is_outside(from, to) =>
            {
                continue;
            }
            Shown::Element(from, to, ..)
            | Shown::Quote(from, to, _)
            | Shown::Beside(from, to)
            | Shown::SetIn(from, to)
            | Shown::Link(from, to, _)
                if is_beside(from, to) =>
            {
                continue;
            }
            Shown::Link(from, to, address) => Shown::Link(place(from), place(to), address),
            Shown::Element(from, to, does, sign) => {
                Shown::Element(place(from), place(to), does, sign)
            }
            Shown::Quote(from, to, seen) => {
                let (from, to) = (place(from), place(to));
                // The program's own mark around all that it quotes.
                if (from, to) == all {
                    continue;
                }
                if !seen {
                    return None;
                }
                Shown::Quote(from, to, seen)
            }
            Shown::Beside(from, to) => {
                let (from, to) = (place(from), place(to));
                if (from, to) == all {
                    continue;
                }
                Shown::Beside(from, to)
            }
            Shown::SetIn(from, to) => {
                let (from, to) = (place(from), place(to));
                // Around the whole quote it moves all alike.
                if from == to || (from, to) == all {
                    continue;
                }
                Shown::SetIn(from, to)
            }
        };
        read.push(shown);
    }
    if !read.iter().any(|shown| matches!(shown, Shown::Quote(..))) {
        read.retain(|shown| !matches!(shown, Shown::SetIn(..)));
    }
    // The color that counts as the quote's own: its only one, or the black or
    // gray that it begins with.
    let mut colors = read.iter().filter_map(color_of);
    let first = colors.next();
    let own = first.filter(|&first| colors.all(|color| color == first) || is_gray(first));
    for shown in &mut read {
        if let Shown::Words(_, Look { color, .. }) | Shown::Element(.., color) = shown {
            *color = color.filter(|_| *color != own);
        }
    }
    Some(read)
}

/// Leaves out words that go on as those before them look.
fn each_look_once(read: &mut Vec<Shown<Place>>) {
    let mut last: Option<Look> = None;
    read.retain(|shown| match shown {
        Shown::Words(_, look) if last.as_ref() == Some(look) => false,
        Shown::Words(_, look) => {
            last = Some(look.clone());
            true
        }
        _ => true,
    });
}

/// Takes out what no plain text can have, of which a quote in one says
/// nothing. A line through words turns them around, so it still counts.
fn as_plain_text(shown: &mut Shown<Place>) -> bool {
    match shown {
        Shown::Words(_, look) => {
            look.values = Default::default();
            look.lines[1] = None;
            look.color = None;
            true
        }
        Shown::Element(_, _, does, _) => does.starts_with("spaces:"),
        Shown::Beside(..) | Shown::SetIn(..) | Shown::Link(..) => false,
        Shown::Quote(..) | Shown::Line(_) | Shown::Unknown => true,
    }
}

fn color_of<At>(shown: &Shown<At>) -> Option<[u8; 3]> {
    match shown {
        Shown::Words(_, look) => look.color,
        Shown::Element(.., sign) => *sign,
        _ => None,
    }
}

fn add(does: &mut String, what: &str, value: &str) {
    for part in [what, ":", value, ";"] {
        does.push_str(part);
    }
}

/// Whether the engine puts a number or a sign before an element: not before a
/// list in a list.
fn is_item(node: &Node, style: &ComputedValues) -> bool {
    style.clone_display().is_list_item() && !matches!(tag(node), "ol" | "ul")
}

impl Unusual {
    fn of(style: &ComputedValues, fonts: &mut Fonts) -> Self {
        let (mut inherited, mut own) = (String::new(), String::new());
        let mut unknown = false;
        let mut value = String::new();
        for (property, usual) in &*USUAL {
            value.clear();
            if style
                .computed_or_resolved_value(*property, None, &mut value)
                .is_err()
            {
                unknown = true;
            }
            let name = property.name();
            if name == "font-family" {
                value = fonts.found(&value).unwrap_or_else(|| usual.clone());
            }
            if value == *usual || is_harmless(name, &value, style) {
                continue;
            }
            unknown |= is_unknown(name);
            let values = if property.inherited() {
                &mut inherited
            } else {
                &mut own
            };
            add(values, name, &value);
        }
        Self {
            room: room(style),
            inherited: inherited.into(),
            own: own.into(),
            unknown,
            own_size: has_own_size(style),
        }
    }
}

/// Whether a style names a font whose letters are all as wide.
fn is_monospaced(style: &ComputedValues) -> bool {
    let fonts = value_of(style, LonghandId::FontFamily).to_lowercase();
    ["mono", "courier", "consolas", "menlo", "monaco"]
        .iter()
        .any(|name| fonts.contains(name))
}

/// The room that margin, border and padding take at the left, the right, the
/// top and the bottom, and what a table puts around its cells.
fn room(style: &ComputedValues) -> [f32; 4] {
    use LonghandId as L;
    let sides = [
        [L::MarginLeft, L::PaddingLeft, L::BorderLeftWidth],
        [L::MarginRight, L::PaddingRight, L::BorderRightWidth],
        [L::MarginTop, L::PaddingTop, L::BorderTopWidth],
        [L::MarginBottom, L::PaddingBottom, L::BorderBottomWidth],
    ];
    let lines = [
        L::BorderLeftStyle,
        L::BorderRightStyle,
        L::BorderTopStyle,
        L::BorderBottomStyle,
    ];
    let size = |value: &str| px(value).unwrap_or(0.0);
    let mut spacing = [0.0; 2];
    let display = style.clone_display().to_css_string();
    if display == "table" {
        let value = value_of(style, L::BorderSpacing);
        let mut values = value.split(' ').map(size);
        let across = values.next().unwrap_or(0.0);
        spacing = [across, values.next().unwrap_or(across)];
    }
    std::array::from_fn(|side| {
        // A border without a line has a width too, and takes no room.
        let line = !matches!(value_of(style, lines[side]).as_str(), "none" | "hidden");
        let [margin, padding, border] = sides[side].map(|room| size(&value_of(style, room)));
        // The text of a cell or a row can stand at the bottom of its height.
        let height = if side == 2 && grows(&display) {
            size(&value_of(style, L::Height))
        } else {
            0.0
        };
        margin + padding + height + if line { border } else { 0.0 } + spacing[side / 2]
    })
}

/// The contrast of the line at the side where the lines of a block begin, and
/// nothing where there is none.
fn side_line(style: &ComputedValues, rtl: bool, behind: Color) -> f32 {
    use LonghandId as L;
    let (width, kind, color) = if rtl {
        (
            L::BorderRightWidth,
            L::BorderRightStyle,
            style.clone_border_right_color(),
        )
    } else {
        (
            L::BorderLeftWidth,
            L::BorderLeftStyle,
            style.clone_border_left_color(),
        )
    };
    let drawn = !matches!(value_of(style, kind).as_str(), "none" | "hidden")
        && px(&value_of(style, width)).is_some_and(|width| width > 0.0);
    if !drawn {
        return 0.0;
    }
    let color = color.resolve_to_absolute(&style.clone_color());
    contrast(composite(color.as_color_color(), behind), behind)
}

/// The height of a line in an element, as the engine takes it.
fn line_height(style: &ComputedValues) -> f32 {
    let size = px(&value_of(style, LonghandId::FontSize)).unwrap_or_default();
    let height = value_of(style, LonghandId::LineHeight);
    px(&height).unwrap_or_else(|| size * height.parse().unwrap_or(USUAL_LINE))
}

/// Whether a sign can change the order of the numbers and signs in its line.
fn turns(c: char) -> bool {
    use BidiClass::{AL, AN, FSI, LRE, LRI, LRO, PDF, PDI, R, RLE, RLI, RLO};
    matches!(
        bidi_class(c),
        R | AL | AN | FSI | LRE | LRI | LRO | PDF | PDI | RLE | RLI | RLO
    )
}

/// A link's address, in one way of writing it, and without the link checker
/// that a mail service puts before it.
fn address(link: &str) -> String {
    let link = link.trim();
    url::Url::parse(link).map_or_else(|_| link.to_owned(), |url| unwrapped(&url).to_string())
}

/// Whether plain text with these words shows them as a link to this address.
fn is_address(words: &str, link: &str) -> bool {
    let words = words.trim();
    let mut links = crate::text_links::links(words);
    links
        .next()
        .is_some_and(|(range, to)| range == (0..words.len()) && address(&to) == link)
}

/// Whether an element has a size of its own, so that what is harmless elsewhere
/// can put text out of it, over other text or where it is cut off. A cell and a
/// row grow with their text.
fn has_own_size(style: &ComputedValues) -> bool {
    use LonghandId as L;
    let is = |property, usual: &[&str]| usual.contains(&value_of(style, property).as_str());
    let grows = grows(&style.clone_display().to_css_string());
    let cuts = !is(L::OverflowX, &["visible"]) || !is(L::OverflowY, &["visible"]);
    let sized = !is(L::Width, &["auto", "100%"]) || !is(L::MaxWidth, &["none", "100%"]);
    let high = !is(L::Height, &["auto"]) || !is(L::MaxHeight, &["none"]);
    cuts && sized || high && !grows
}

/// Whether an element's height is the least that it has (CSS 2.2, 17.5.3).
fn grows(display: &str) -> bool {
    matches!(display, "table-cell" | "table-row")
}

/// Every property that the engine knows, with its usual value.
static USUAL: LazyLock<Vec<(LonghandId, String)>> = LazyLock::new(|| {
    let usual =
        ComputedValues::initial_values_with_font_override(style_structs::Font::initial_values());
    NonCustomPropertyId::iter()
        .filter_map(|property| property.as_longhand())
        .filter(|property| !property.is_logical())
        .map(|property| (property, value_of(&usual, property)))
        .collect()
});

fn value_of(style: &ComputedValues, property: LonghandId) -> String {
    let mut value = String::new();
    // Writing into a string doesn't fail.
    let _ = style.computed_or_resolved_value(property, None, &mut value);
    value
}

/// Whether nobody can be misled by this final value of a property where the
/// other message has another one.
fn is_harmless(property: &str, value: &str, style: &ComputedValues) -> bool {
    let display = style.clone_display();
    let inline = display.is_inline_flow();
    match property {
        // Read by themselves for every element (`Reading::open`).
        "direction"
        | "display"
        | "color"
        | "background-color"
        | "list-style-type"
        | "text-decoration-color" => true,
        "text-decoration-line" => !value.contains("overline"),
        "font-size" => px(value).is_some_and(|size| TEXT_SIZES.contains(&size)),
        "line-height" => {
            let size = px(&value_of(style, LonghandId::FontSize)).unwrap_or(f32::INFINITY);
            let lines = px(value).map(|height| height / size);
            lines
                .or_else(|| value.parse().ok())
                .is_some_and(|lines| LINE_HEIGHTS.contains(&lines))
        }
        // Where a line stands in its block, and where it breaks: the words
        // follow each other as before.
        "text-align" | "text-align-last" | "overflow-wrap" | "word-break" | "line-break" => true,
        // Kept spaces that set columns are found with the words.
        "white-space-collapse" => true,
        // The room around a block. It moves all of the block, and not over
        // another. In a line it could stand for a column.
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" | "padding-top"
        | "padding-right" | "padding-bottom" | "padding-left" => {
            !inline && (value == "auto" || is_room(value))
        }
        // The room between cells, whose columns count themselves.
        "border-spacing" => value.split(' ').all(is_room),
        // Lines around a block, beside its text. In a line of text they can
        // run through the next one. The room that they take is added up.
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            !inline && is_room(value)
        }
        "border-top-style"
        | "border-right-style"
        | "border-bottom-style"
        | "border-left-style"
        | "border-top-color"
        | "border-right-color"
        | "border-bottom-color"
        | "border-left-color"
        | "border-collapse" => true,
        // All the room there is, as a block has without it.
        "width" | "max-width" => value == "100%",
        "height" => grows(&display.to_css_string()) && is_room(value),
        // They only say what widths mean, and those count themselves.
        "box-sizing" | "table-layout" => true,
        // Where the text of a cell stands in it, beside that of its row.
        "alignment-baseline" | "baseline-shift" => display.to_css_string().starts_with("table"),
        // Alone it moves nothing: each inset counts.
        "position" => value == "relative",
        "top" | "right" | "bottom" | "left" => value == "0px",
        // A block is a paragraph of its own without it, and which side its
        // lines begin on is read by itself (`Reading::is_rtl`).
        "unicode-bidi" => matches!(value, "isolate" | "plaintext") && !inline,
        // The shape of a line under text.
        "text-decoration-style" => !style
            .clone_text_decoration_line()
            .to_css_string()
            .contains("line-through"),
        // The pointer, and the language that a program names.
        "cursor" | "-x-lang" => true,
        // Nothing is typed in a message, and nothing changes while it shows.
        "caret-color" => true,
        _ if property.starts_with("transition-") => true,
        _ => false,
    }
}

/// Properties that keep a quote open even where both messages have the same,
/// as they don't say what shows, or where.
fn is_unknown(property: &str) -> bool {
    matches!(
        property,
        // The same address can stand for another picture.
        "background-image" | "border-image-source" | "content" | "list-style-image" | "mask-image"
        // It stands wherever the page has room, or doesn't show.
        | "position" | "visibility"
        // Its colors depend on the system's.
        | "color-scheme"
        // They cut off what is harmless elsewhere.
        | "clip-path" | "clip"
    )
}

/// Letters stay the same letters in these fonts, which programs and systems
/// name for text. Any other can show signs in their place.
const TEXT_FONTS: &[&str] = &[
    "-apple-system",
    "aptos",
    "arial",
    "arial narrow",
    "arial unicode ms",
    "batang",
    "book antiqua",
    "bookman old style",
    "calibri",
    "calibri light",
    "cambria",
    "candara",
    "cantarell",
    "century gothic",
    "comic sans ms",
    "consolas",
    "constantia",
    "corbel",
    "courier",
    "courier new",
    "dejavu sans",
    "dejavu sans mono",
    "dejavu serif",
    "dengxian",
    "dotum",
    "garamond",
    "geneva",
    "georgia",
    "gulim",
    "helvetica",
    "helvetica neue",
    "inter",
    "lato",
    "liberation mono",
    "liberation sans",
    "liberation serif",
    "lucida console",
    "lucida grande",
    "lucida sans unicode",
    "malgun gothic",
    "meiryo",
    "menlo",
    "microsoft jhenghei",
    "microsoft yahei",
    "monaco",
    "montserrat",
    "ms gothic",
    "ms mincho",
    "ms pgothic",
    "noto sans",
    "noto serif",
    "nsimsun",
    "open sans",
    "palatino",
    "palatino linotype",
    "pingfang hk",
    "pingfang sc",
    "pingfang tc",
    "pmingliu",
    "poppins",
    "roboto",
    "segoe ui",
    "sf mono",
    "sf pro text",
    "simhei",
    "simsun",
    "tahoma",
    "times",
    "times new roman",
    "trebuchet ms",
    "ubuntu",
    "verdana",
    "yu gothic",
    "yu mincho",
    "メイリオ",
    "宋体",
    "微軟正黑體",
    "微软雅黑",
    "新細明體",
    "游ゴシック",
    "等线",
    "黑体",
    "굴림",
    "돋움",
    "맑은 고딕",
    "바탕",
];

/// These are always there.
const GENERIC_FONTS: &[&str] = &[
    "serif",
    "sans-serif",
    "monospace",
    "cursive",
    "fantasy",
    "system-ui",
];

/// The fonts of this device.
struct Fonts(Option<Collection>);

impl Fonts {
    fn of_system() -> Self {
        Self(crate::renderer::named_fonts())
    }

    /// The font that the engine takes of `families`, unless it is one for
    /// text. All of them can be there while the device's aren't known.
    fn found(&mut self, families: &str) -> Option<String> {
        families
            .split(',')
            .map(|family| family.trim().trim_matches(['"', '\'']).to_lowercase())
            .find(|family| {
                GENERIC_FONTS.contains(&family.as_str())
                    || self
                        .0
                        .as_mut()
                        .is_none_or(|fonts| fonts.family_by_name(family).is_some())
            })
            .filter(|family| {
                ![GENERIC_FONTS, TEXT_FONTS]
                    .concat()
                    .contains(&family.as_str())
            })
    }
}

/// The sign before an item. Programs swap the three bullets.
fn marker(kind: &str) -> String {
    match kind {
        "disc" | "circle" | "square" => "bullet".to_owned(),
        kind => kind.to_owned(),
    }
}

fn is_room(value: &str) -> bool {
    px(value).is_some_and(|room| (0.0..=MOST_ROOM).contains(&room))
}

fn px(value: &str) -> Option<f32> {
    value.strip_suffix("px")?.parse().ok()
}

fn rgb(color: Color) -> [u8; 3] {
    let [red, green, blue, _] = color.components;
    [red, green, blue].map(|part| (part * 255.0).round() as u8)
}

fn is_gray(color: [u8; 3]) -> bool {
    let [red, green, blue] = color;
    neutral(Color::from_rgb8(red, green, blue))
}

/// Whether text of a color can be read on what is behind it.
fn is_seen(color: Color, behind: Color) -> bool {
    contrast(composite(color, behind), behind) >= LEAST_CONTRAST
}

#[cfg(test)]
#[path = "reading_tests.rs"]
mod tests;
