use super::*;
use crate::email_document::append_escaped;
use crate::remote::{ResourceState, resource_key};
use std::collections::HashMap;
use style::computed_values::{unicode_bidi::T as UnicodeBidi, visibility::T as Visibility};
use style::values::computed::LengthPercentage;
use style::values::generics::length::{MaxSize, Size};

/// Decoded pictures of this many bytes, as of a photo, take long to come back.
const LARGE_PICTURES: usize = 2_000_000;

fn reads_rtl(node: &blitz_dom::Node) -> bool {
    if let Some(inline) = node
        .element_data()
        .and_then(|e| e.inline_layout_data.as_ref())
    {
        return inline.layout.is_rtl();
    }
    node.primary_styles()
        .is_some_and(|s| !s.writing_mode.is_bidi_ltr())
}

/// These RGBA pixels as a `data:` address.
fn encoded(pixels: &[u8], width: u32, height: u32) -> Option<String> {
    use base64::Engine;

    /// Photos of more pixels take too long as a PNG, and too much space.
    const LARGE: usize = 1024 * 1024;
    let mut bytes = Vec::new();
    let (rgba, _) = pixels.as_chunks::<4>();
    let kind = if rgba.len() > LARGE && rgba.iter().all(|pixel| pixel[3] == u8::MAX) {
        let rgb: Vec<u8> = rgba.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
            .ok()?;
        "jpeg"
    } else {
        image::ImageEncoder::write_image(
            image::codecs::png::PngEncoder::new(&mut bytes),
            pixels,
            width,
            height,
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
        "png"
    };
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:image/{kind};base64,{data}"))
}

pub(super) fn visible(node: &blitz_dom::Node) -> bool {
    node.primary_styles().is_none_or(|style| {
        !style.clone_display().is_none() && style.clone_visibility() == Visibility::Visible
    })
}
/// Elements that hold no text of the message.
fn metadata(node: &blitz_dom::Node) -> bool {
    node.element_data().is_some_and(|e| {
        matches!(
            e.name.local.as_str(),
            "head" | "style" | "script" | "title" | "template"
        )
    })
}
fn excluded(node: &blitz_dom::Node) -> bool {
    metadata(node) || !visible(node)
}
fn boundary(output: &mut String, count: usize) {
    while output.ends_with(' ') || output.ends_with('\t') {
        output.pop();
    }
    if !output.is_empty() {
        let existing = output.chars().rev().take_while(|c| *c == '\n').count();
        for _ in existing..count {
            output.push('\n');
        }
    }
}
/// The message's text. Plain text has no summary to open a closed section
/// with, so it shows what the section holds, as mail clients without
/// collapsible sections do.
pub(super) fn plain_text(document: &HtmlDocument) -> String {
    text_under(document, document.root_node().id, None, true)
}
/// Whether [`plain_text`] has anything in it. This stops at the first that it
/// would have.
pub(super) fn has_text(document: &HtmlDocument) -> bool {
    let mut stack = vec![document.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        if metadata(node) || (!visible(node) && !details::hidden_by_closed_section(document, id)) {
            continue;
        }
        // A list item has its mark.
        let written = node.data.is_element_with_tag_name(&local_name!("li"))
            || (node.data.is_element_with_tag_name(&local_name!("img"))
                && node
                    .data
                    .attr(local_name!("alt"))
                    .is_some_and(|alt| !alt.trim().is_empty()))
            || node
                .text_data()
                .is_some_and(|text| !text.content.trim().is_empty());
        if written {
            return true;
        }
        stack.extend(node.children.iter().rev());
    }
    false
}
/// The text under `root` that the reader shows.
pub(super) fn subtree_text(document: &HtmlDocument, root: NodeId) -> String {
    text_under(document, root, None, false)
}
/// Text that a CSS image has taken the place of is still read aloud and
/// quoted, as this follows the document. CSS Generated Content calls it
/// suppressed, but behind a logo it is mostly the name the logo shows. Search,
/// selection and links follow the layout, which doesn't have it.
fn text_under(
    document: &HtmlDocument,
    root: NodeId,
    without: Option<NodeId>,
    closed_sections: bool,
) -> String {
    let mut output = String::new();
    // Whether nothing stood in the line so far, of lines that share a `div`.
    let mut empty_line = true;
    let mut stack = vec![(root, false, false)];
    while let Some((id, end, pre)) = stack.pop() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        if metadata(node)
            || without == Some(id)
            // Text right inside a section has no box of its own to be hidden.
            || (!closed_sections && details::hidden_by_closed_section(document, id))
            || (!visible(node)
                && !(closed_sections && details::hidden_by_closed_section(document, id)))
        {
            continue;
        }
        let tag = node
            .element_data()
            .map(|e| e.name.local.as_str())
            .unwrap_or("");
        let block = matches!(
            tag,
            "p" | "div"
                | "section"
                | "article"
                | "blockquote"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "ul"
                | "ol"
                | "pre"
        );
        if end {
            if block {
                boundary(&mut output, 2);
            } else if matches!(tag, "li" | "tr") {
                boundary(&mut output, 1);
            } else if matches!(tag, "td" | "th") {
                output.push('\t');
            }
            continue;
        }
        if block {
            boundary(&mut output, 2);
            empty_line = true;
        }
        if tag == "br" {
            output.push('\n');
        }
        if tag == "li" {
            boundary(&mut output, 1);
            output.push_str("• ");
        }
        if tag == "img"
            && let Some(alt) = node.data.attr(local_name!("alt"))
        {
            output.push_str(alt);
        }
        if let Some(text) = node.text_data() {
            if pre {
                output.push_str(&text.content);
            } else {
                let lines = lines::hold(document, node);
                for c in text.content.chars() {
                    if lines && c == '\n' {
                        // Each line is as in a `div` of its own, and an empty
                        // one as if it held a `br`.
                        if std::mem::replace(&mut empty_line, true) {
                            output.push('\n');
                        }
                        boundary(&mut output, 2);
                        continue;
                    }
                    empty_line = false;
                    if c.is_whitespace() {
                        if !output.is_empty() && !output.ends_with(char::is_whitespace) {
                            output.push(' ');
                        }
                    } else {
                        output.push(c);
                    }
                }
            }
        }
        stack.push((id, true, pre));
        stack.extend(
            node.children
                .iter()
                .rev()
                .map(|id| (*id, false, pre || tag == "pre")),
        );
    }
    output.trim().to_owned()
}

/// Whether the rows that are no links hold all of the text that shows, once.
fn hold_all<'a>(rows: impl IntoIterator<Item = &'a crate::ReaderItem>, shown: &str) -> bool {
    shown.is_empty()
        || rows
            .into_iter()
            .filter(|item| item.url.is_empty())
            .flat_map(|item| item.name.as_str().split_whitespace())
            .eq(shown.split_whitespace())
}

fn is_action(item: &crate::ReaderItem) -> bool {
    !item.url.is_empty() || item.kind == "section"
}

impl GpuEmailRenderer {
    pub fn reader_items(&self) -> Vec<crate::ReaderItem> {
        let Some(email) = &self.email else {
            return vec![];
        };
        let sections = details::sections(&email.document);
        let mut items = Vec::new();
        // The button of what the message repeats, and how many rows are in
        // the section that it opens.
        let quote = quotes::section(&email.document);
        let mut button = None;
        let mut quoted = 0;
        email.document.visit(|id, node| {
            let chain = email.document.node_chain(id);
            if !visible(node)
                || chain
                    .iter()
                    .any(|id| email.document.get_node(*id).is_some_and(excluded))
                // A summary is one button, so nothing inside it is listed apart.
                || chain[1..]
                    .iter()
                    .any(|&id| details::summarized_section(&email.document, id).is_some())
            {
                return;
            }
            if let Some((section, open)) = details::summarized_section(&email.document, id) {
                let repeated = quote == Some(section);
                if repeated {
                    button = Some(items.len());
                } else if quote.is_some_and(|quote| chain.contains(&quote)) {
                    quoted += 1;
                }
                items.push(crate::ReaderItem {
                    name: if repeated {
                        (&*quotes::name()).into()
                    } else {
                        subtree_text(&email.document, id).into()
                    },
                    kind: "section".into(),
                    rtl: reads_rtl(node),
                    section: sections
                        .iter()
                        .position(|&listed| listed == section)
                        .unwrap_or_default() as i32,
                    open,
                    y: node.absolute_position(0.0, 0.0).y * self.zoom,
                    ..Default::default()
                });
                return;
            }
            let Some(e) = node.element_data() else {
                return;
            };
            if lines::are_paragraphs(node) {
                let rows = self.rows_of_lines(&email.document, id);
                if quote.is_some_and(|quote| chain.contains(&quote)) {
                    quoted += rows.len();
                }
                items.extend(rows);
                return;
            }
            let tag = e.name.local.as_str();
            // Listed after its line.
            if tag == "a"
                && node
                    .parent
                    .and_then(|id| email.document.get_node(id))
                    .is_some_and(lines::are_paragraphs)
            {
                return;
            }
            let semantic = matches!(
                tag,
                "p" | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "li"
                    | "tr"
                    | "img"
                    | "a"
                    | "pre"
                    | "blockquote"
            );
            let inline_root = e
                .inline_layout_data
                .as_ref()
                .filter(|inline| !inline.text.trim().is_empty());
            // A quote made up of blocks already has one row per child.
            // Adding its whole subtree again would lose their directions.
            if (!semantic || tag == "blockquote") && inline_root.is_none() {
                return;
            }
            // Nested anchors are separate actionable records; paragraphs keep
            // their complete sentence for a useful reading order.
            let name = if semantic {
                subtree_text(&email.document, id)
            } else {
                let inline = inline_root.unwrap();
                inline
                    .document_text(0..inline.text.len())
                    .unwrap()
                    .into_owned()
            };
            if name.is_empty() {
                return;
            }
            let url = if tag == "a" {
                node.data
                    .attr(local_name!("href"))
                    .and_then(browser_url)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            quoted += usize::from(quote.is_some_and(|quote| chain.contains(&quote)));
            items.push(crate::ReaderItem {
                name: name.into(),
                rtl: reads_rtl(node),
                url: url.into(),
                kind: (if tag.starts_with('h') {
                    "heading"
                } else if tag == "img" {
                    "image"
                } else {
                    tag
                })
                .into(),
                y: node.absolute_position(0.0, 0.0).y * self.zoom,
                ..Default::default()
            });
        });
        let document = &email.document;
        let root = document.root_node().id;
        let Some((quote, button)) = quote.zip(button) else {
            let shown = subtree_text(document, root);
            if !hold_all(items.iter(), &shown) {
                self.put_all_first(document, &mut items, &shown, |_| true);
            }
            return items;
        };
        // What the message repeats is checked apart, so that its rows come
        // after its button and the button stays where it is.
        let mut after = items.split_off(button + 1 + quoted);
        let mut repeated = items.split_off(button + 1);
        let button = items.pop();
        let shown = text_under(document, root, Some(quote), false);
        if !hold_all(items.iter().chain(&after), &shown) {
            after.retain(is_action);
            self.put_all_first(document, &mut items, &shown, |id| {
                !document.node_chain(id).contains(&quote)
            });
        }
        let shown = subtree_text(document, quote);
        if !hold_all(repeated.iter(), &shown) {
            self.put_all_first(document, &mut repeated, &shown, |id| {
                document.node_chain(id).contains(&quote)
            });
        }
        items.extend(button);
        items.append(&mut repeated);
        items.append(&mut after);
        items
    }
    /// One row for each line that shares the `div` `id`, and after it one for
    /// each link in it.
    fn rows_of_lines(&self, document: &HtmlDocument, id: NodeId) -> Vec<crate::ReaderItem> {
        let Some((node, inline)) = document.get_node(id).zip(text::inline(document, id)) else {
            return Vec::new();
        };
        let kind = node
            .element_data()
            .map_or("", |element| element.name.local.as_str());
        let top = node.absolute_position(0.0, 0.0).y;
        let spans = text::spans(inline, 0..inline.text.len());
        let mut spans = spans.iter().peekable();
        let mut shown = inline.layout.lines().peekable();
        let mut rows = Vec::new();
        for line in lines::paragraphs(document, id, inline) {
            // The first of the lines that it wraps into.
            while shown
                .peek()
                .is_some_and(|shown| shown.text_range().end <= line.start)
            {
                shown.next();
            }
            let y = shown.peek().map_or(0.0, |shown| {
                inline.block_offset + shown.metrics().block_min_coord / inline.layout.scale()
            });
            let row = |name: &str, kind: &str, url: String| crate::ReaderItem {
                name: name.into(),
                rtl: reads_rtl(node),
                url: url.into(),
                kind: kind.into(),
                y: (top + y) * self.zoom,
                ..Default::default()
            };
            let text = inline.document_text(line.clone()).unwrap_or_default();
            if !text.trim().is_empty() {
                rows.push(row(&text, kind, String::new()));
            }
            let mut last = None;
            while let Some((_, source)) = spans.next_if(|(range, _)| range.start < line.end) {
                let Some(link) = anchor_for_node(document, *source) else {
                    continue;
                };
                if last.replace(link) == Some(link) {
                    continue;
                }
                let url = document
                    .get_node(link)
                    .and_then(|node| node.data.attr(local_name!("href")))
                    .and_then(browser_url)
                    .unwrap_or_default();
                rows.push(row(&subtree_text(document, link), "a", url));
            }
        }
        rows
    }
    /// Puts one row for each paragraph that `within` takes before the rows of
    /// links and sections, which are all that is left of the others. Mixed
    /// inline/block containers can leave visible text in an anonymous layout
    /// box with no semantic element of its own, and rows built only from
    /// retained element layouts would silently omit that text.
    fn put_all_first(
        &self,
        document: &HtmlDocument,
        rows: &mut Vec<crate::ReaderItem>,
        shown: &str,
        within: impl Fn(NodeId) -> bool,
    ) {
        let mut paragraphs: Vec<_> = self
            .unit_order
            .iter()
            .filter(|&&id| within(id))
            .filter_map(|&id| Some((id, text::inline(document, id)?)))
            .flat_map(|(id, inline)| {
                let paragraphs = lines::paragraphs(document, id, inline);
                paragraphs.into_iter().map(move |range| (inline, range))
            })
            .filter_map(|(inline, range)| {
                let name = inline.document_text(range)?;
                (!name.trim().is_empty()).then(|| crate::ReaderItem {
                    name: name.as_ref().into(),
                    rtl: inline.layout.is_rtl(),
                    kind: "text".into(),
                    ..Default::default()
                })
            })
            .collect();
        if !hold_all(&paragraphs, shown) {
            // Image descriptions and list markers may have no layout
            // text. Keep them and resolve each line independently.
            paragraphs = shown
                .lines()
                .filter(|s| !s.trim().is_empty())
                .map(|line| crate::ReaderItem {
                    rtl: unicode_bidi::get_base_direction(line) == unicode_bidi::Direction::Rtl,
                    name: line.into(),
                    kind: "text".into(),
                    ..Default::default()
                })
                .collect();
        }
        rows.retain(is_action);
        paragraphs.append(rows);
        *rows = paragraphs;
    }
    pub fn plain_text(&self) -> String {
        self.email
            .as_ref()
            .map(super::PreparedEmail::plain_text)
            .unwrap_or_default()
    }
    pub fn link_at(&self, x: f32, y: f32) -> Option<String> {
        let email = self.email.as_ref()?;
        let hit = email.document.hit(x / self.zoom, y / self.zoom)?;
        anchor_url_for_node(&email.document, hit.node_id)
    }
    /// What the link at a point shows, as `EmailLink::text` has it.
    pub fn link_text_at(&self, x: f32, y: f32) -> String {
        self.email
            .as_ref()
            .and_then(|email| {
                let hit = email.document.hit(x / self.zoom, y / self.zoom)?;
                let anchor = anchor_for_node(&email.document, hit.node_id)?;
                Some(subtree_text(&email.document, anchor))
            })
            .unwrap_or_default()
    }
    /// Whether text is drawn at a point, rather than an image or empty space.
    pub fn text_at(&self, x: f32, y: f32) -> bool {
        self.email
            .as_ref()
            .and_then(|email| email.document.hit(x / self.zoom, y / self.zoom))
            .is_some_and(|hit| hit.is_text)
    }
    /// The attachment that the image at a point shows, or would if it could
    /// be shown, when it is one of the message's own.
    pub fn image_at(&self, x: f32, y: f32) -> Option<i64> {
        let email = self.email.as_ref()?;
        let shown = email
            .document
            .hit(x / self.zoom, y / self.zoom)
            .and_then(|hit| email.document.get_node(hit.node_id))
            .filter(|node| node.data.is_element_with_tag_name(&local_name!("img")));
        match shown {
            Some(node) => attachment(node),
            None => self.missing_image_at(x, y, |node, _| attachment(node)),
        }
    }
    /// The web address of the image at a point that was loaded and can't be
    /// shown. One that wasn't allowed to load has none here, so its server
    /// never hears of the reader this way.
    pub fn missing_image_url_at(&self, x: f32, y: f32) -> Option<String> {
        self.missing_image_at(x, y, |node, state| {
            // The provider records either one only for an image it may load.
            if !matches!(state, Some(ResourceState::Limited | ResourceState::Failed)) {
                return None;
            }
            let source = node.data.attr(local_name!("src"))?.trim();
            url::Url::parse(source)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https"))
                .map(String::from)
        })
    }
    /// What `find` says of the missing image whose box is at a point.
    fn missing_image_at<T>(
        &self,
        x: f32,
        y: f32,
        find: impl Fn(&blitz_dom::Node, Option<ResourceState>) -> Option<T>,
    ) -> Option<T> {
        let (x, y) = (x / self.zoom, y / self.zoom);
        let mut found = None;
        self.missing_images(|node, state| {
            let pos = node.absolute_position(0.0, 0.0);
            let size = node.final_layout().size;
            if (pos.x..pos.x + size.width).contains(&x)
                && (pos.y..pos.y + size.height).contains(&y)
            {
                found = find(node, state);
            }
        });
        found
    }
    /// Where a link to `fragment` within the message scrolls to. Like a
    /// browser, it targets the first element with that id, or else the first
    /// `<a>` with that name, and opens the closed sections around it.
    pub fn fragment_y(&mut self, fragment: &str) -> Option<f32> {
        let email = self.email.as_mut()?;
        let value = url::Url::parse(&format!("https://email.invalid/{fragment}")).ok()?;
        let encoded = value.fragment()?;
        let fragment = percent_encoding::percent_decode_str(encoded)
            .decode_utf8()
            .ok()?;
        if fragment.is_empty() {
            return Some(0.0);
        }
        let (mut by_id, mut by_name) = (None, None);
        email.document.visit(|id, node| {
            if by_id.is_none() && node.data.attr(local_name!("id")) == Some(fragment.as_ref()) {
                by_id = Some(id);
            }
            if by_name.is_none()
                && node.data.is_element_with_tag_name(&local_name!("a"))
                && node.data.attr(local_name!("name")) == Some(fragment.as_ref())
            {
                by_name = Some(id);
            }
        });
        let target = by_id.or(by_name)?;
        if details::reveal(&mut email.document, target) {
            email.sections_changed = true;
            self.relayout_now();
        }
        let email = self.email.as_ref()?;
        Some(
            email
                .document
                .get_node(target)?
                .absolute_position(0.0, 0.0)
                .y
                * self.zoom,
        )
    }
}

/// The images of a message that don't show and that its reader would miss.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MissingImageCounts {
    /// Loading went wrong, and may work another time.
    pub failed: i32,
    /// Over a limit of size or number, which no retry changes.
    pub limited: i32,
}

/// The smallest side of an image anyone looks at. Smaller ones are trackers
/// and spacers.
const SMALLEST_IMAGE: f32 = 4.0;

/// Whether the message itself asks for an image smaller than
/// [`SMALLEST_IMAGE`]. One that names no size isn't tiny, though it takes no
/// room until it loads, and neither is one whose box is larger all the same.
fn tiny(node: &blitz_dom::Node) -> bool {
    let Some(style) = node.primary_styles() else {
        return false;
    };
    let size = node.final_layout().size;
    if size.width >= SMALLEST_IMAGE && size.height >= SMALLEST_IMAGE {
        return false;
    }
    let position = style.get_position();
    let small = |length: &LengthPercentage| {
        let length = length.to_length();
        length.is_some_and(|length| length.px() < SMALLEST_IMAGE)
    };
    let capped = [&position.max_width, &position.max_height]
        .into_iter()
        .any(|size| matches!(size, MaxSize::LengthPercentage(length) if small(&length.0)));
    if capped {
        return true;
    }
    [
        (&position.width, local_name!("width")),
        (&position.height, local_name!("height")),
    ]
    .into_iter()
    .any(|(size, attribute)| match size {
        Size::LengthPercentage(length) => small(&length.0),
        Size::Auto => node
            .data
            .attr(attribute)
            .and_then(|value| value.trim().trim_end_matches("px").parse::<f32>().ok())
            .is_some_and(|length| length < SMALLEST_IMAGE),
        _ => false,
    })
}

/// The attachment an image shows, when it is one of the message's own: the
/// core names it.
fn attachment(node: &blitz_dom::Node) -> Option<i64> {
    node.data
        .attr(blitz_dom::LocalName::from(
            flectar_mail_core::mime::IMAGE_ATTACHMENT_ATTRIBUTE,
        ))?
        .parse()
        .ok()
}

/// What became of loading an image, or `None` if it was never asked for.
fn image_state(
    ledger: &HashMap<(usize, u64), ResourceState>,
    document: &HtmlDocument,
    node: &blitz_dom::Node,
) -> Option<ResourceState> {
    let source = node.data.attr(local_name!("src"))?;
    // The core draws the message's own images in, and leaves this of one over
    // its limits.
    if source == "cid:" && attachment(node).is_some() {
        return Some(ResourceState::Limited);
    }
    let state = |url: &str| ledger.get(&resource_key(document.id(), url)).copied();
    // The provider knows an address as the URL parser writes it.
    state(source).or_else(|| state(url::Url::parse(source.trim()).ok()?.as_str()))
}

impl GpuEmailRenderer {
    /// Calls `each` with every image that should show and doesn't, and with
    /// what became of loading it.
    fn missing_images(&self, mut each: impl FnMut(&blitz_dom::Node, Option<ResourceState>)) {
        let Some(email) = &self.email else {
            return;
        };
        let ledger = self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        email.document.visit(|id, node| {
            if node.data.is_element_with_tag_name(&local_name!("img"))
                && node
                    .element_data()
                    .is_some_and(|element| element.raster_image_data().is_none())
                && !email
                    .document
                    .node_chain(id)
                    .iter()
                    .any(|id| email.document.get_node(*id).is_some_and(excluded))
            {
                let mut state = image_state(&ledger, &email.document, node);
                // One that has just arrived shows with the document's next
                // update, which marks it if it can't be decoded.
                let unavailable = matches!(
                    node.element_data().and_then(|element| element.image_data()),
                    Some(blitz_dom::node::ImageData::Unavailable)
                );
                if state == Some(ResourceState::Ready) && !unavailable {
                    state = Some(ResourceState::Loading);
                }
                each(node, state);
            }
        });
    }

    /// Whether the pictures it has hold `LARGE_PICTURES` or more with all their
    /// pixels. It keeps fewer of a picture that shows smaller, but reading that
    /// again takes as long.
    pub fn has_large_pictures(&self) -> bool {
        let mut bytes = 0;
        if let Some(email) = &self.email {
            email.document.visit(|_, node| {
                let element = node.element_data();
                if let Some(image) = element.and_then(|element| element.raster_image_data())
                    && !image.is_only_size()
                {
                    bytes += 4 * image.width as usize * image.height as usize;
                }
            });
        }
        bytes >= LARGE_PICTURES
    }

    pub fn missing_image_counts(&self) -> MissingImageCounts {
        let mut counts = MissingImageCounts::default();
        self.missing_images(|node, state| match state {
            Some(ResourceState::Loading | ResourceState::Blocked) => {}
            _ if tiny(node) => {}
            Some(ResourceState::Limited) => counts.limited += 1,
            _ => counts.failed += 1,
        });
        counts
    }

    /// The pictures from the web that the message shows, to print with it.
    pub(crate) fn pictures_from_the_web(&self) -> crate::email_document::Pictures {
        let mut pictures = crate::email_document::Pictures::new();
        let Some(email) = &self.email else {
            return pictures;
        };
        email.document.visit(|_, node| {
            let source = node.data.attr(local_name!("src")).unwrap_or("");
            if !crate::email_document::is_remote(source)
                || pictures.contains_key(source)
                || !visible(node)
            {
                return;
            }
            let raster = node
                .element_data()
                .and_then(|element| element.raster_image_data());
            let Some(raster) = raster else {
                return;
            };
            // Paper shows more than the screen, where it may have been made
            // smaller.
            let url = email.document.base_url().join(source);
            let whole = url
                .ok()
                .and_then(|url| email.document.image_bytes(url.as_str()))
                .and_then(|bytes| crate::remote::image_decode_limits().decode(bytes).ok());
            let raster = whole.as_ref().unwrap_or(raster);
            if raster.is_only_size() {
                return;
            }
            // Each strip also holds a row of its neighbours.
            let row_bytes = raster.pixel_width as usize * 4;
            let strips: Vec<&[u8]> = raster
                .strips
                .iter()
                .map(|strip| {
                    let above = (strip.y - strip.first_row()) as usize * row_bytes;
                    let painted = strip.paint_height as usize * row_bytes;
                    &strip.data.data()[above..above + painted]
                })
                .collect();
            if let Some(data) = encoded(&strips.concat(), raster.pixel_width, raster.pixel_height) {
                let width = raster.width;
                let picture = crate::email_document::Picture { data, width };
                pictures.insert(source.to_owned(), picture);
            }
        });
        pictures
    }

    pub fn image_placeholders(&self) -> Vec<crate::ReaderImage> {
        let mut items = Vec::new();
        self.missing_images(|node, state| {
            let pos = node.absolute_position(0.0, 0.0);
            let size = node.final_layout().size;
            if size.width < SMALLEST_IMAGE || size.height < SMALLEST_IMAGE {
                return;
            }
            let state = match state {
                Some(ResourceState::Loading) => "loading",
                Some(ResourceState::Blocked) => "blocked",
                Some(ResourceState::Limited) => "limited",
                _ => "failed",
            };
            items.push(crate::ReaderImage {
                x: pos.x * self.zoom,
                y: pos.y * self.zoom,
                width: size.width * self.zoom,
                height: size.height * self.zoom,
                alt: node.data.attr(local_name!("alt")).unwrap_or("").into(),
                state: state.into(),
            });
        });
        items
    }
}

/// The only inline markup emitted to the clipboard. Use computed
/// directions, including resolved auto direction, even for partial copies.
#[derive(PartialEq)]
enum CopyTag {
    Isolate(bool),
    Link(String),
    Bold,
    Italic,
}

impl CopyTag {
    fn open(&self, out: &mut String) {
        match self {
            Self::Isolate(true) => out.push_str(r#"<bdi dir="rtl">"#),
            Self::Isolate(false) => out.push_str(r#"<bdi dir="ltr">"#),
            Self::Link(url) => {
                out.push_str(r#"<a href=""#);
                append_escaped(out, url);
                out.push_str(r#"">"#);
            }
            Self::Bold => out.push_str("<strong>"),
            Self::Italic => out.push_str("<em>"),
        }
    }

    fn close(&self, out: &mut String) {
        out.push_str(match self {
            Self::Isolate(_) => "</bdi>",
            Self::Link(_) => "</a>",
            Self::Bold => "</strong>",
            Self::Italic => "</em>",
        });
    }
}

fn copy_tags(document: &HtmlDocument, root: NodeId, source: NodeId) -> Vec<(NodeId, CopyTag)> {
    let mut tags = Vec::new();
    for id in document.node_chain(source).into_iter().rev() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        let Some(element) = node.element_data() else {
            continue;
        };
        if id != root
            && node.primary_styles().is_some_and(|style| {
                style.clone_display().outside()
                    == style::values::specified::box_::DisplayOutside::Inline
                    && style.clone_unicode_bidi() != UnicodeBidi::Normal
            })
        {
            tags.push((id, CopyTag::Isolate(reads_rtl(node))));
        }
        match element.name.local.as_str() {
            "a" => {
                if let Some(url) = node.data.attr(local_name!("href")).and_then(browser_url) {
                    tags.push((id, CopyTag::Link(url)));
                }
            }
            "b" | "strong" => tags.push((id, CopyTag::Bold)),
            "i" | "em" => tags.push((id, CopyTag::Italic)),
            _ => {}
        }
    }
    tags
}

impl GpuEmailRenderer {
    /// Build a small passive clipboard fragment in logical text order. Never
    /// copy email CSS, event attributes, or remote image references.
    pub fn selected_html(&self) -> String {
        let Some(email) = &self.email else {
            return String::new();
        };
        let doc = &email.document;
        let mut html = String::new();
        for (root, start, end) in doc.get_text_selection_ranges() {
            let Some(inline) = text::inline(doc, root) else {
                continue;
            };
            for paragraph in lines::selected(doc, root, inline, start..end) {
                let mut open: Vec<(NodeId, CopyTag)> = Vec::new();
                let before = html.len();
                for (range, source) in text::spans(inline, paragraph) {
                    if !doc.get_node(source).is_some_and(visible) {
                        continue;
                    }
                    let Some(content) = inline.document_text(range).filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if html.len() == before {
                        html.push_str(if inline.layout.is_rtl() {
                            r#"<p dir="rtl" style="white-space:pre-wrap">"#
                        } else {
                            r#"<p dir="ltr" style="white-space:pre-wrap">"#
                        });
                    }
                    // A direction boundary or a link can enclose several styles.
                    // Keep its scope intact across those changes.
                    let tags = copy_tags(doc, root, source);
                    let common = open.iter().zip(&tags).take_while(|(a, b)| a == b).count();
                    for (_, tag) in open[common..].iter().rev() {
                        tag.close(&mut html);
                    }
                    for (_, tag) in &tags[common..] {
                        tag.open(&mut html);
                    }
                    open = tags;
                    append_escaped(&mut html, &content);
                }
                if html.len() != before {
                    for (_, tag) in open.iter().rev() {
                        tag.close(&mut html);
                    }
                    html.push_str("</p>");
                }
            }
        }
        html
    }
}

#[cfg(test)]
mod picture_tests {
    use super::*;
    use base64::Engine;

    fn decoded(address: &str, kind: &str) -> image::RgbaImage {
        let data = address
            .strip_prefix(&format!("data:image/{kind};base64,"))
            .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .unwrap();
        image::load_from_memory(&bytes).unwrap().to_rgba8()
    }

    #[test]
    fn pictures_keep_their_size_and_transparency() {
        let pixels = [255, 0, 0, 255, 0, 0, 255, 128];
        let logo = decoded(&encoded(&pixels, 2, 1).unwrap(), "png");
        assert_eq!(logo.dimensions(), (2, 1));
        assert_eq!(logo.into_raw(), pixels);

        let photo = [90, 120, 60, 255].repeat(1200 * 900);
        let photo = decoded(&encoded(&photo, 1200, 900).unwrap(), "jpeg");
        assert_eq!(photo.dimensions(), (1200, 900));
    }
}
