//! Whether the reader shows a quote just as it shows the message quoted.
//!
//! The engine works out the styles of both messages as it does for the
//! reader, without laying them out, and one function reads both. It doesn't
//! ask what a value does. Each property whose final value isn't the usual one
//! has to have the same in both, at the same words, and so does each element
//! that does more than its style says. [`is_harmless`] has the only
//! exceptions, and what isn't known counts. In doubt the quote stays open.
//!
//! It runs on the threads of the search, never on the one that draws.

use super::text::{body, content, nodes, tag};
use crate::email_document::ScannedHtml;
use crate::message_appearance::{AppearanceDocument, EmailAppearance};
use blitz_dom::util::{Color, ToColorColor};
use blitz_dom::{BaseDocument, DocumentConfig, LocalName, Node, NodeId};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use flectar_mail_core::repeated_text::{
    Candidate, ComparedText, Written, is_block, is_embedded, is_inline, is_picture,
};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ops::RangeInclusive;
use std::rc::Rc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use style::properties::{ComputedValues, LonghandId, NonCustomPropertyId, style_structs};
use style::servo_arc::Arc as StyleArc;
use style_traits::ToCss;

/// Text of these sizes, in pixels, reads the same. Smaller text is easily
/// overlooked, and larger text can leave the page.
const TEXT_SIZES: RangeInclusive<f32> = 9.0..=100.0;
/// Lines of these heights, by the size of their text, stay apart, and close
/// enough to be read as one text.
const LINE_HEIGHTS: RangeInclusive<f32> = 0.9..=5.0;
/// Room beyond this, in pixels, can put text where nobody looks.
const MOST_ROOM: f32 = 300.0;
/// So many spaces in a line set columns.
const COLUMN_SPACES: usize = 3;

/// Whether the reply shows the words it ends with as the earlier message
/// does, in the sender's colors and in those of `appearance`. False as well
/// once `stopped` is set.
pub(crate) fn shows_alike(
    candidate: &Candidate,
    appearance: EmailAppearance,
    stopped: &AtomicBool,
) -> bool {
    let html = |written| match written {
        Written::Html(html) => String::from(html),
        Written::Text(text) => crate::plain_text_view::compared_document(text),
    };
    let (Some(reply), Some(earlier)) = (candidate.reply(), candidate.earlier()) else {
        return false;
    };
    alike(
        &html(reply),
        &html(earlier),
        &candidate.end,
        appearance,
        stopped,
    )
}

fn alike(
    reply: &str,
    earlier: &str,
    end: &str,
    appearance: EmailAppearance,
    stopped: &AtomicBool,
) -> bool {
    let read = |html: &str, quoted: bool| {
        (!stopped.load(Ordering::Relaxed))
            .then(|| read(html, end, quoted, appearance))
            .flatten()
    };
    let Some(quote) = read(reply, true) else {
        return false;
    };
    read(earlier, false).is_some_and(|earlier| quote == earlier)
}

/// What a message shows of `end`: of the end that is folded in the reply, and
/// of the beginning in the message that is quoted. First in the sender's
/// colors, then as the reader adapts them. None where that can't be told.
fn read(
    html: &str,
    end: &str,
    quoted: bool,
    appearance: EmailAppearance,
) -> Option<[Vec<Shown>; 2]> {
    let mut document = styled(html, ColorScheme::Light)?;
    let sender = Reading::of(&document, end, quoted, Color::WHITE)?;
    if appearance.scheme() != ColorScheme::Light {
        document = styled(html, appearance.scheme())?;
    }
    let mut adapted = AppearanceDocument::new(appearance);
    if !appearance.original && adapted.adapt_styles(&mut document) {
        document.resolve_stylist(0.0);
    }
    let reader = Reading::of(&document, end, quoted, appearance.canvas())?;
    Some([sender, reader])
}

/// The document of a message as the reader makes it, with its styles worked
/// out and no pictures. None for one that the reader shows in another way, or
/// not the same at each size of the window.
fn styled(html: &str, scheme: ColorScheme) -> Option<HtmlDocument> {
    let html = ScannedHtml::new(html);
    let (html, None) = html.bounded() else {
        return None;
    };
    let (width, height) = (
        crate::renderer::INITIAL_WIDTH,
        crate::renderer::INITIAL_HEIGHT,
    );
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
    document.visit(|id, node| {
        conditional |= tag(node) == "style" && has_conditions(&content(&document, id));
    });
    if conditional {
        return None;
    }
    document.resolve_stylist(0.0);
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

/// How a run of words shows, or what an element does to those in it.
#[derive(Clone, Debug, PartialEq)]
enum Shown {
    Words(usize, Look),
    /// Where the words before the element end, and those in it.
    Element(usize, usize, String),
}

/// How words look.
#[derive(Clone, Debug, PartialEq)]
struct Look {
    /// The inherited values that aren't the usual ones.
    values: Rc<str>,
    struck: bool,
    underlined: bool,
    /// None for the color that the quote begins with. Programs give a whole
    /// quote a color of its own, and each link one in some way or other.
    color: Option<[u8; 3]>,
    /// None for the page's own color, or the reader's.
    background: Option<[u8; 3]>,
    /// Where a link leads.
    link: Option<Rc<str>>,
}

/// What an element passes on to those in it beside its inherited values.
#[derive(Clone)]
struct Around {
    struck: bool,
    underlined: bool,
    linked: bool,
    link: Option<Rc<str>>,
    /// The color behind the text.
    behind: [u8; 3],
    marked: Option<[u8; 3]>,
    page: [u8; 3],
    /// Its children stand beside each other.
    in_row: bool,
    /// The table around has only one cell, so it moves nothing.
    one_cell: bool,
    /// How far in all of this sets the text, from the left and the right.
    set_in: [f32; 2],
}

/// The values of a style that aren't the usual ones.
#[derive(Default)]
struct Unusual {
    inherited: Rc<str>,
    own: Rc<str>,
    /// How far in it sets the text, from the left and the right.
    set_in: [f32; 2],
    /// Text can't be compared under it.
    unknown: bool,
}

struct Reading<'a> {
    document: &'a BaseDocument,
    canvas: [u8; 3],
    words: ComparedText,
    shown: Vec<Shown>,
    /// By the address of the style, which many elements share.
    styles: HashMap<usize, Rc<Unusual>>,
    /// The spaces since the last letter, in this line.
    spaces: usize,
    line_has_text: bool,
    /// The first message shown inside this one was reached.
    ended: bool,
    unknown: bool,
}

impl<'a> Reading<'a> {
    fn of(
        document: &'a BaseDocument,
        end: &str,
        quoted: bool,
        canvas: Color,
    ) -> Option<Vec<Shown>> {
        let nodes = if quoted {
            nodes(document, end)?
        } else {
            document.get_node(body(document)?)?.children.to_vec()
        };
        let canvas = rgb(canvas);
        let mut reading = Self {
            document,
            canvas,
            words: ComparedText::default(),
            shown: Vec::new(),
            styles: HashMap::new(),
            spaces: 0,
            line_has_text: false,
            ended: false,
            unknown: false,
        };
        let mut around = HashMap::new();
        for node in nodes {
            // What stands around a quote acts on it, too.
            let mut outer = Around {
                struck: false,
                underlined: false,
                linked: false,
                link: None,
                behind: canvas,
                marked: None,
                page: canvas,
                in_row: false,
                one_cell: false,
                set_in: [0.0; 2],
            };
            let mut chain = Vec::new();
            let mut parent = document.get_node(node)?.parent;
            while let Some(id) = parent {
                chain.push(id);
                parent = document.get_node(id)?.parent;
            }
            for id in chain.into_iter().rev() {
                if document.get_node(id)?.element_data().is_none() {
                    continue;
                }
                let inner = match around.entry(id) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(new) => {
                        let (inner, place) = reading.open(id, &outer)?;
                        if let Some(Shown::Element(_, to, _)) =
                            place.map(|place| &mut reading.shown[place])
                        {
                            *to = usize::MAX;
                        }
                        new.insert(inner)
                    }
                };
                outer = inner.clone();
            }
            reading.node(node, &outer);
        }
        reading.compared(end, quoted)
    }

    /// What is read of `end`, if that is what shows.
    fn compared(self, end: &str, quoted: bool) -> Option<Vec<Shown>> {
        let words = self.words.as_str();
        let rest = words.strip_prefix(end)?;
        if self.unknown || !rest.is_empty() && (quoted || !rest.starts_with(' ')) {
            return None;
        }
        let whole = rest.is_empty();
        let base = self.shown.iter().find_map(|shown| match shown {
            Shown::Words(_, look) => look.color,
            Shown::Element(..) => None,
        });
        let mut compared: Vec<Shown> = Vec::new();
        let mut last: Option<Look> = None;
        for shown in self.shown {
            match shown {
                Shown::Words(at, mut look) if at < end.len() => {
                    look.color = look.color.filter(|_| look.color != base);
                    if last.as_ref() != Some(&look) {
                        last = Some(look.clone());
                        compared.push(Shown::Words(at, look));
                    }
                }
                Shown::Element(from, to, what) if whole || from < end.len() => {
                    compared.push(Shown::Element(from, to.min(end.len()), what));
                }
                // What the earlier message goes on with can still act on it.
                Shown::Element(..) => return None,
                Shown::Words(..) => {}
            }
        }
        Some(compared)
    }

    fn node(&mut self, id: NodeId, around: &Around) {
        let Some(node) = self.document.get_node(id).filter(|_| !self.ended) else {
            return;
        };
        if let Some(text) = node.text_data() {
            self.text(node, &text.content, around);
            return;
        }
        if node.element_data().is_none() {
            return;
        }
        if is_embedded(node.data.attr(LocalName::from("class"))) {
            self.ended = true;
            return;
        }
        let Some((inner, place)) = self.open(id, around) else {
            return;
        };
        let line = node
            .primary_styles()
            .is_none_or(|style| !style.clone_display().is_inline_flow());
        if line {
            self.end_line();
        }
        for &child in &node.children {
            self.node(child, &inner);
        }
        if line {
            self.end_line();
        }
        let end = self.words.as_str().len();
        if let Some(Shown::Element(_, to, _)) = place.map(|place| &mut self.shown[place]) {
            *to = end;
        }
    }

    fn end_line(&mut self) {
        self.words.end_line();
        self.spaces = 0;
        self.line_has_text = false;
    }

    fn text(&mut self, node: &Node, text: &str, around: &Around) {
        let Some(parent) = node.parent.and_then(|id| self.document.get_node(id)) else {
            return;
        };
        let Some(style) = parent.primary_styles() else {
            self.unknown = true;
            return;
        };
        let values = self.unusual(&style);
        let kept = style.clone_white_space_collapse().to_css_string() != "collapse";
        let color = style.clone_color().as_color_color();
        let look = Look {
            values: Rc::clone(&values.inherited),
            struck: around.struck,
            underlined: around.underlined && !around.linked,
            color: (!around.linked).then_some(rgb(color)),
            background: around.marked,
            link: around.link.clone(),
        };
        let lines = text.split_inclusive(|c| kept && c == '\n');
        for line in lines {
            for c in line.chars() {
                match c {
                    '\t' if kept => self.spaces += COLUMN_SPACES,
                    ' ' if !kept => self.spaces = self.spaces.max(1),
                    c if c.is_whitespace() && (kept || !c.is_ascii_whitespace()) => {
                        self.spaces += 1;
                    }
                    c if c.is_whitespace() => {}
                    _ => {
                        // They can put a number under another heading.
                        self.unknown |= self.line_has_text && self.spaces >= COLUMN_SPACES;
                        self.spaces = 0;
                        self.line_has_text = true;
                    }
                }
            }
            if let Some(at) = self.words.push_text(line) {
                // Text that nobody can read, and what its style can't tell.
                let faint = color.components[3] < 0.5 || near(rgb(color), around.behind);
                self.unknown |= faint || values.unknown;
                self.shown.push(Shown::Words(at, look.clone()));
            }
            if kept && line.ends_with('\n') {
                self.end_line();
            }
        }
    }

    /// Reads an element without what it holds. Returns what it passes on, and
    /// the place of what it does among what is shown, if it does something.
    /// None for one that doesn't show.
    fn open(&mut self, id: NodeId, around: &Around) -> Option<(Around, Option<usize>)> {
        let node = self.document.get_node(id)?;
        let name = tag(node);
        let Some(style) = node.primary_styles() else {
            self.unknown = true;
            return None;
        };
        let display = style.clone_display();
        if display.is_none() {
            return None;
        }
        let attribute = |name: &str| node.data.attr(LocalName::from(name));
        let page = matches!(name, "html" | "body");
        self.unknown |= is_picture(name) || !(is_inline(name) || is_block(name));
        // Of a group only one is open.
        self.unknown |= name == "details" && attribute("name").is_some();
        self.unknown |= self.has_generated_content(node);
        let values = self.unusual(&style);
        self.unknown |= values.unknown;

        let mut inner = around.clone();
        for (all, own) in inner.set_in.iter_mut().zip(values.set_in) {
            *all += own;
            self.unknown |= *all > MOST_ROOM;
        }
        let color = style.clone_color();
        let background = style
            .clone_background_color()
            .resolve_to_absolute(&color)
            .as_color_color();
        if background.components[3] > 0.0 {
            let behind = over(background, around.behind);
            inner.behind = behind;
            if page {
                inner.page = behind;
            } else {
                inner.marked = (behind != inner.page && behind != self.canvas).then_some(behind);
            }
        }
        let lines = style.clone_text_decoration_line().to_css_string();
        inner.struck |= lines.contains("line-through");
        inner.underlined |= lines.contains("underline");
        if name == "a"
            && let Some(address) = attribute("href")
        {
            inner.linked = true;
            inner.link = link(address, &content(self.document, id));
        }

        let mut does = values.own.to_string();
        let mut add = |what: &str, value: &str| {
            does.push_str(what);
            does.push(':');
            does.push_str(value);
            does.push(';');
        };
        let shown_as = display.to_css_string();
        inner.in_row = false;
        inner.one_cell &= matches!(shown_as.as_str(), "table-row" | "table-row-group");
        match shown_as.as_str() {
            "block" | "inline" | "table-row-group" | "table-column" | "table-column-group" => {}
            "table" => {
                inner.one_cell = self.cells(id) <= 1;
                if !inner.one_cell {
                    add("columns", &style.clone_direction().to_css_string());
                }
            }
            "table-row" | "table-cell" if around.one_cell => {}
            "list-item" => add(
                "item",
                &marker(&style.clone_list_style_type().to_css_string()),
            ),
            other => {
                add("display", other);
                inner.in_row = other.contains("flex") || other.contains("grid");
                if inner.in_row {
                    add("columns", &style.clone_direction().to_css_string());
                }
            }
        }
        if around.in_row {
            add("part", "");
        }
        if name == "br" {
            self.end_line();
        } else if name == "hr" {
            add("rule", "");
        }
        for span in ["colspan", "rowspan", "span"] {
            if let Some(value) = attribute(span).filter(|value| value.trim() != "1") {
                add(span, value);
            }
        }
        if name == "li"
            && let Some(value) = attribute("value")
        {
            add("value", value);
        }
        if name == "details" {
            add(
                "open",
                if attribute("open").is_some() {
                    "yes"
                } else {
                    "no"
                },
            );
        }
        // The engine numbers the items among an element's children anew.
        if node.children.iter().any(|&child| self.is_item(child)) {
            let start = attribute("start").filter(|start| name == "ol" && start.trim() != "1");
            add("items from", start.unwrap_or_default());
            if name == "ol" && attribute("reversed").is_some() {
                add("reversed", "");
            }
        }
        let place = (!does.is_empty()).then(|| {
            let at = self.words.as_str().len();
            self.shown.push(Shown::Element(at, at, does));
            self.shown.len() - 1
        });
        Some((inner, place))
    }

    fn is_item(&self, id: NodeId) -> bool {
        self.document
            .get_node(id)
            .and_then(Node::primary_styles)
            .is_some_and(|style| style.clone_display().is_list_item())
    }

    /// How many cells a table has, without those of tables in it.
    fn cells(&self, table: NodeId) -> usize {
        let mut cells = 0;
        let mut left = vec![table];
        while let Some(node) = left.pop().and_then(|id| self.document.get_node(id)) {
            for &child in &node.children {
                let display = self
                    .document
                    .get_node(child)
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

    fn unusual(&mut self, style: &StyleArc<ComputedValues>) -> Rc<Unusual> {
        let values: &ComputedValues = style;
        Rc::clone(
            self.styles
                .entry(std::ptr::from_ref(values).addr())
                .or_insert_with(|| Rc::new(Unusual::of(values))),
        )
    }
}

impl Unusual {
    fn of(style: &ComputedValues) -> Self {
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
            if value == *usual || is_harmless(name, &value, style) {
                continue;
            }
            unknown |= is_unknown(name);
            let values = if property.inherited() {
                &mut inherited
            } else {
                &mut own
            };
            for part in [name, ":", &value, ";"] {
                values.push_str(part);
            }
        }
        let sides = [
            [LonghandId::MarginLeft, LonghandId::PaddingLeft],
            [LonghandId::MarginRight, LonghandId::PaddingRight],
        ];
        let room = |property| px(&value_of(style, property)).unwrap_or(0.0);
        Self {
            set_in: sides.map(|side| side.map(room).iter().sum()),
            inherited: inherited.into(),
            own: own.into(),
            unknown,
        }
    }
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
        // Read by themselves: see `Reading::open` and `Reading::text`.
        "display" | "color" | "background-color" | "text-decoration-line" | "list-style-type" => {
            true
        }
        // Letters stay the same letters in another font, but for fonts of
        // signs. Programs name their own.
        "font-family" => !is_symbol_font(value),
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
        // run through the next one.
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
        // They only say what widths mean, and those count themselves.
        "box-sizing" | "table-layout" => true,
        // Where the text of a cell stands in it, beside that of its row.
        "alignment-baseline" | "baseline-shift" => display.to_css_string().starts_with("table"),
        // Alone it moves nothing: each inset counts.
        "position" => value == "relative",
        "top" | "right" | "bottom" | "left" => value == "0px",
        // A block is a paragraph of its own without it.
        "unicode-bidi" => value == "isolate" && !inline,
        // The color and shape of a line under text. Of one through it, a
        // color could hide it.
        "text-decoration-color" | "text-decoration-style" => !style
            .clone_text_decoration_line()
            .to_css_string()
            .contains("line-through"),
        // The pointer, and the language that a program names.
        "cursor" | "-x-lang" => true,
        _ => false,
    }
}

/// Properties that keep a quote open even where both messages have the same,
/// as they don't say what shows, or where.
fn is_unknown(property: &str) -> bool {
    matches!(
        property,
        // The same address can stand for another picture.
        "background-image" | "border-image-source" | "list-style-image" | "mask-image"
        // It stands wherever the page has room, or doesn't show.
        | "position" | "visibility"
        // Its colors depend on the system's.
        | "color-scheme"
    )
}

/// Fonts that show signs in place of letters.
fn is_symbol_font(family: &str) -> bool {
    let family = family
        .to_lowercase()
        .replace("segoe ui symbol", "")
        .replace("noto sans symbols", "");
    [
        "dings", "dingbat", "symbol", "marlett", "mt extra", "barcode", "code 39", "code 128",
        "icon", "icomoon", "awesome", "glyph",
    ]
    .iter()
    .any(|name| family.contains(name))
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

/// Where a link leads, unless its own text says so, as when a program makes
/// links of the addresses in a text.
fn link(address: &str, text: &str) -> Option<Rc<str>> {
    fn bare(address: &str) -> &str {
        let address = address.trim();
        ["https://", "http://", "mailto:"]
            .into_iter()
            .find_map(|scheme| address.strip_prefix(scheme))
            .unwrap_or(address)
            .trim_end_matches('/')
    }
    (bare(address) != bare(text)).then(|| Rc::from(address.trim()))
}

fn rgb(color: Color) -> [u8; 3] {
    let [red, green, blue, _] = color.components;
    [red, green, blue].map(|part| (part * 255.0).round() as u8)
}

fn over(color: Color, behind: [u8; 3]) -> [u8; 3] {
    let alpha = color.components[3];
    let mut mixed = rgb(color);
    for (part, behind) in mixed.iter_mut().zip(behind) {
        *part = (f32::from(*part) * alpha + f32::from(behind) * (1.0 - alpha)).round() as u8;
    }
    mixed
}

/// Whether text of the one color can't be read on the other.
fn near(one: [u8; 3], other: [u8; 3]) -> bool {
    let apart: u16 = one
        .iter()
        .zip(other)
        .map(|(&one, other)| u16::from(one.abs_diff(other)))
        .sum();
    apart < 90
}

#[cfg(test)]
#[path = "reading_tests.rs"]
mod tests;
