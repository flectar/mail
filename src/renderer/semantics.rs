use super::*;
use crate::email_document::append_escaped;
use crate::remote::{ResourceState, resource_key};
use blitz_dom::node::{
    ListItemLayout, ListItemLayoutPosition, Marker, SpecialElementData, TextLayout,
};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};
use style::computed_values::{unicode_bidi::T as UnicodeBidi, visibility::T as Visibility};
use style::counter_style::CounterStyle;
use style::values::computed::{FontStyle, LengthPercentage, TextDecorationLine};
use style::values::generics::length::{MaxSize, Size};
use style::values::specified::box_::{DisplayInside, DisplayOutside};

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
/// Whether a laid out node shows something of its own. The lines of a hidden
/// one can hold an element that is visible again.
pub(super) fn shows(document: &BaseDocument, node: &blitz_dom::Node) -> bool {
    visible(node)
        || node
            .element_data()
            .and_then(|element| element.inline_layout_data.as_deref())
            .is_some_and(|inline| text::shown_chars(document, inline).next().is_some())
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
/// Whether nothing under `node` shows, whatever its own style is. What is only
/// `visibility: hidden` can hold something visible.
pub(super) fn left_out(node: &blitz_dom::Node) -> bool {
    metadata(node) || is_none(node)
}
fn is_none(node: &blitz_dom::Node) -> bool {
    node.primary_styles()
        .is_some_and(|style| style.clone_display().is_none())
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
    let mut stack = vec![(root, false, false, !document.hides_text(root))];
    while let Some((id, end, pre, shown)) = stack.pop() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        if metadata(node)
            || without == Some(id)
            || quotes::is_words_of_button(document, node)
            // Text right inside a section has no box of its own to be hidden.
            || (!closed_sections && details::hidden_by_closed_section(document, id))
            || (is_none(node)
                && !(closed_sections && details::hidden_by_closed_section(document, id)))
        {
            continue;
        }
        // Text has the visibility of the element around it.
        let shown = node.primary_styles().map_or(shown, |style| {
            style.clone_visibility() == Visibility::Visible
        });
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
            } else if shown && matches!(tag, "td" | "th") {
                output.push('\t');
            }
            continue;
        }
        if block {
            boundary(&mut output, 2);
        }
        if shown && tag == "br" {
            output.push('\n');
        }
        if tag == "li" {
            boundary(&mut output, 1);
            if shown {
                output.push_str("• ");
            }
        }
        if shown
            && tag == "img"
            && let Some(alt) = node.data.attr(local_name!("alt"))
        {
            output.push_str(alt);
        }
        if let Some(text) = node.text_data().filter(|_| shown) {
            if pre {
                output.push_str(&text.content);
            } else {
                for c in text.content.chars() {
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
        stack.push((id, true, pre, shown));
        stack.extend(
            node.children
                .iter()
                .rev()
                .map(|id| (*id, false, pre || tag == "pre", shown)),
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
            if chain
                .iter()
                .any(|id| email.document.get_node(*id).is_some_and(left_out))
                // A summary is one button, so nothing inside it is listed apart.
                || chain[1..]
                    .iter()
                    .any(|&id| details::summarized_section(&email.document, id).is_some())
            {
                return;
            }
            if let Some((section, open)) =
                details::summarized_section(&email.document, id).filter(|_| visible(node))
            {
                let repeated = quote == Some(section);
                if repeated {
                    button = Some(items.len());
                } else if quote.is_some_and(|quote| chain.contains(&quote)) {
                    quoted += 1;
                }
                items.push(crate::ReaderItem {
                    name: if repeated {
                        (&*quotes::name(&email.document, section)).into()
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
            let tag = e.name.local.as_str();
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
                text::shown_chars(&email.document, inline_root.unwrap())
                    .map(|(_, c)| c)
                    .collect()
            };
            if name.trim().is_empty() {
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
            .filter_map(|&id| {
                let inline = text::inline(document, id)?;
                let name: String = text::shown_chars(document, inline)
                    .map(|(_, c)| c)
                    .collect();
                (!name.trim().is_empty()).then(|| crate::ReaderItem {
                    name: name.into(),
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
            .map(|e| plain_text(&e.document))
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
    // The provider knows an address as the URL parser writes it, which is how a
    // plain data address reads already.
    state(source).or_else(|| {
        if crate::remote::plain_data_address(source).is_some() {
            return None;
        }
        state(url::Url::parse(source.trim()).ok()?.as_str())
    })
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
                && visible(node)
                && !email
                    .document
                    .node_chain(id)
                    .iter()
                    .any(|id| email.document.get_node(*id).is_some_and(left_out))
            {
                each(node, image_state(&ledger, &email.document, node));
            }
        });
    }

    /// Whether the message's decoded pictures hold `LARGE_PICTURES` or more.
    pub fn has_large_pictures(&self) -> bool {
        let mut bytes = 0;
        if let Some(email) = &self.email {
            email.document.visit(|_, node| {
                let element = node.element_data();
                if let Some(image) = element.and_then(|element| element.raster_image_data()) {
                    let strips = image.strips.iter();
                    bytes += strips.map(|strip| strip.data.data().len()).sum::<usize>();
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

    /// The pictures from the web that the message shows, for its page in a browser or on paper.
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

/// A tag of the only markup emitted to the clipboard, made for an element. Use
/// computed directions, including resolved auto direction, even for partial
/// copies.
#[derive(Clone)]
struct CopyTag {
    element: NodeId,
    name: &'static str,
    /// Whether it reads from the right, where it names its direction.
    rtl: Option<bool>,
    attributes: String,
    /// The number that an item shows.
    number: Option<i64>,
    /// How many columns a cell takes.
    columns: usize,
    /// How many empty cells go before a cell, to keep it in its column.
    empty_before: usize,
}

impl CopyTag {
    fn new(element: NodeId, name: &'static str, rtl: Option<bool>) -> Self {
        Self {
            element,
            name,
            rtl,
            attributes: String::new(),
            number: None,
            columns: 1,
            empty_before: 0,
        }
    }

    /// One that text stands in, with its spaces as they are.
    fn with_text(element: NodeId, name: &'static str, rtl: Option<bool>) -> Self {
        Self {
            attributes: r#" style="white-space:pre-wrap""#.to_owned(),
            ..Self::new(element, name, rtl)
        }
    }

    fn is_same(&self, other: &Self) -> bool {
        (self.element, self.name) == (other.element, other.name)
    }

    fn is_cell(&self) -> bool {
        matches!(self.name, "td" | "th")
    }

    /// Whether what is in it is bold by itself.
    fn is_bold(&self) -> bool {
        self.name == "th" || HEADINGS.contains(&self.name)
    }

    fn open(&self, out: &mut String) {
        out.push_str(&"<td></td>".repeat(self.empty_before));
        out.push('<');
        out.push_str(self.name);
        match self.rtl {
            Some(true) => out.push_str(r#" dir="rtl""#),
            Some(false) => out.push_str(r#" dir="ltr""#),
            None => {}
        }
        out.push_str(&self.attributes);
        out.push('>');
    }

    fn close(&self, out: &mut String) {
        out.push_str("</");
        out.push_str(self.name);
        out.push('>');
    }
}

const HEADINGS: [&str; 6] = ["h1", "h2", "h3", "h4", "h5", "h6"];

/// The copied part of a paragraph, a table's cell or another line.
struct CopiedLine {
    root: NodeId,
    rtl: bool,
    /// Its text, by the elements it is in.
    text: Vec<(String, NodeId)>,
}

impl CopiedLine {
    fn new(document: &HtmlDocument, root: NodeId, mut copied: Range<usize>) -> Option<Self> {
        let node = document.get_node(root)?;
        if quotes::is_words_of_button(document, node) {
            return None;
        }
        let inline = text::inline(document, root)?;
        // A bullet or number inside its line is laid out as part of the text.
        let element = node.element_data()?;
        if let Some(ListItemLayout {
            marker,
            position: ListItemLayoutPosition::Inside,
        }) = element.list_item_data.as_deref()
        {
            let end = match marker {
                Marker::Char(bullet) => marker_end(&inline.text, &format!("{bullet} ")),
                Marker::String(number) => marker_end(&inline.text, number),
            };
            copied.start = copied.start.max(end);
        }
        let text: Vec<_> = text::spans(inline, copied)
            .into_iter()
            .filter(|(_, source)| document.get_node(*source).is_some_and(visible))
            .map(|(range, source)| (copied_text(inline, range), source))
            .filter(|(text, _)| !text.is_empty())
            .collect();
        (!text.is_empty()).then(|| Self {
            root,
            rtl: inline.layout.is_rtl(),
            text,
        })
    }

    /// Spaces don't count, as a selection by words leaves out the last one.
    fn letters(&self) -> usize {
        let text = self.text.iter().flat_map(|(text, _)| text.chars());
        text.filter(|c| !c.is_whitespace()).count()
    }

    /// Leaves out the line break that ends a paragraph and doesn't show.
    fn trim_end(&mut self) {
        while self.letters() > 0
            && let Some((text, _)) = self.text.last_mut()
        {
            text.truncate(text.trim_end_matches('\n').len());
            if !text.is_empty() {
                break;
            }
            self.text.pop();
        }
    }
}

/// Where `marker` ends, which a line starts with. As in any text, its spaces
/// may have been collapsed there.
fn marker_end(line: &str, marker: &str) -> usize {
    let mut rest = line;
    for character in marker.chars() {
        let after = rest.strip_prefix(|shown: char| {
            shown == character || shown.is_ascii_whitespace() && character.is_ascii_whitespace()
        });
        rest = after.unwrap_or(rest);
    }
    line.len() - rest.len()
}

/// The number that a list item shows, and the `type` of a list that shows it
/// so: in letters, as a Roman numeral, or else in digits.
fn shown_number(item: &blitz_dom::Node, shown: &str) -> (Option<i64>, &'static str) {
    let style = item.primary_styles().map(|s| s.clone_list_style_type().0);
    let name = match &style {
        Some(CounterStyle::Name(name)) => &*name.0,
        _ => "",
    };
    let (kind, letters) = match name {
        "lower-alpha" | "lower-latin" => ("a", "abcdefghijklmnopqrstuvwxyz"),
        "upper-alpha" | "upper-latin" => ("A", "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
        "lower-roman" => ("i", ""),
        "upper-roman" => ("I", ""),
        "lower-greek" => ("1", "αβγδεζηθικλμνξοπρστυφχψω"),
        _ => ("1", ""),
    };
    // All show some numbers in digits, such as 0.
    let number = shown.parse().ok().or_else(|| match (kind, letters) {
        ("i" | "I", _) => {
            let mut before = 0;
            Some(shown.bytes().fold(0, |number, numeral| {
                let value = match numeral.to_ascii_lowercase() {
                    b'i' => 1,
                    b'v' => 5,
                    b'x' => 10,
                    b'l' => 50,
                    b'c' => 100,
                    b'd' => 500,
                    _ => 1000,
                };
                // A lower one before it counts against it.
                let less = if before < value { 2 * before } else { 0 };
                before = value;
                number + value - less
            }))
        }
        (_, "") => None,
        _ => {
            let count = letters.chars().count();
            let number = shown.chars().try_fold(0, |number, letter| {
                let place = letters.chars().position(|own| own == letter)?;
                Some(number * count + place + 1)
            });
            number?.try_into().ok()
        }
    });
    (number, kind)
}

/// The text of `range`, with a tab where one is laid out as spaces.
fn copied_text(inline: &TextLayout, range: Range<usize>) -> String {
    let mut text = String::new();
    let mut at = range.start;
    for tab in &inline.tabs {
        if at < tab.end && tab.start < range.end {
            text.extend(inline.document_text(at..tab.start.max(at)));
            text.push('\t');
            at = tab.end.min(range.end);
        }
    }
    text.extend(inline.document_text(at..range.end));
    text
}

fn display_inside(document: &HtmlDocument, id: NodeId) -> Option<DisplayInside> {
    let node = document.get_node(id)?;
    Some(node.primary_styles()?.clone_display().inside())
}

/// The tables with copied cells side by side. As for the plain text, others
/// only lay out what is in them.
fn copied_tables(document: &HtmlDocument, lines: &[CopiedLine]) -> HashSet<NodeId> {
    let parent = |id| document.get_node(id)?.parent;
    // The next of these around an element.
    let around = |id, insides: &[DisplayInside]| {
        let chain = document.node_chain(id).into_iter();
        chain
            .filter_map(|id| Some((id, display_inside(document, id)?)))
            .find(|(_, inside)| insides.contains(inside))
    };
    lines
        .windows(2)
        .filter_map(|lines| {
            let (cell, _) = around(lines[0].root, &[DisplayInside::TableCell])?;
            let (next, _) = around(lines[1].root, &[DisplayInside::TableCell])?;
            let row = parent(cell).filter(|row| cell != next && parent(next) == Some(*row))?;
            let (table, inside) = around(row, &[DisplayInside::Table, DisplayInside::TableCell])?;
            (inside == DisplayInside::Table).then_some(table)
        })
        .collect()
}

/// The lists, quotes and `tables` a line is in, from the outermost.
fn copy_blocks(document: &HtmlDocument, tables: &HashSet<NodeId>, root: NodeId) -> Vec<CopyTag> {
    let mut blocks: Vec<CopyTag> = Vec::new();
    let mut lists: Vec<CopyTag> = Vec::new();
    for id in document.node_chain(root).into_iter().rev() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        let Some(element) = node.element_data() else {
            continue;
        };
        let name = element.name.local.as_str();
        let rtl = Some(reads_rtl(node));
        let around = blocks.last().map(|tag| tag.name);
        match display_inside(document, id) {
            Some(DisplayInside::Table) if tables.contains(&id) => {
                blocks.push(CopyTag::new(id, "table", rtl));
            }
            Some(DisplayInside::TableRow) if around == Some("table") => {
                blocks.push(CopyTag::new(id, "tr", None));
            }
            Some(DisplayInside::TableCell) if matches!(around, Some("table" | "tr")) => {
                // Style sheets can lay cells side by side without a row.
                if around == Some("table") {
                    blocks.push(CopyTag::new(node.parent.unwrap_or(id), "tr", None));
                }
                let is_heading = name == "th" && is_bold(node);
                let name = if is_heading { "th" } else { "td" };
                let mut cell = CopyTag::with_text(id, name, rtl);
                let columns = node.data.attr(local_name!("colspan"));
                if let Some(columns) = columns.and_then(|value| value.trim().parse::<u16>().ok())
                    && columns > 1
                {
                    cell.columns = columns.into();
                    cell.attributes
                        .push_str(&format!(r#" colspan="{columns}""#));
                }
                blocks.push(cell);
            }
            _ => {}
        }
        match name {
            "ul" | "menu" | "dir" => lists.push(CopyTag::new(id, "ul", rtl)),
            "ol" => lists.push(CopyTag::new(id, "ol", rtl)),
            "li" => {
                // Without a bullet or number it is a list in name only, such
                // as a row of links.
                let Some(item) = &element.list_item_data else {
                    lists.pop();
                    continue;
                };
                let Some(list) = lists.last_mut() else {
                    continue;
                };
                let number = match &item.marker {
                    Marker::String(number) => number.strip_suffix(". "),
                    Marker::Char(_) => None,
                };
                list.name = if number.is_some() { "ol" } else { "ul" };
                let mut tag = CopyTag::with_text(id, "li", rtl);
                if let Some(number) = number {
                    let (number, kind) = shown_number(node, number);
                    tag.number = number;
                    if kind != "1" {
                        list.attributes = format!(r#" type="{kind}""#);
                    }
                    // The numbers stay when the first items aren't copied.
                    if let Some(number) = number.filter(|number| *number != 1) {
                        list.attributes.push_str(&format!(r#" start="{number}""#));
                    }
                }
                blocks.append(&mut lists);
                blocks.push(tag);
            }
            "blockquote" => blocks.push(CopyTag::new(id, "blockquote", None)),
            _ => {}
        }
    }
    blocks
}

/// Keeps the numbers that items show where they don't go on from the item
/// before, as after one that only holds a picture.
fn keep_numbers(lines: &mut [Vec<CopyTag>]) {
    let mut last: HashMap<NodeId, (NodeId, i64)> = HashMap::new();
    for tags in lines {
        for index in 1..tags.len() {
            let (list, item) = (tags[index - 1].element, tags[index].element);
            let Some(number) = tags[index].number else {
                // A list whose first item isn't copied can begin with a list in
                // it, and then counts from 1.
                last.entry(list).or_insert((list, 0));
                continue;
            };
            if let Some((before, last)) = last.insert(list, (item, number))
                && before != item
                && last.checked_add(1) != Some(number)
            {
                let value = format!(r#" value="{number}""#);
                tags[index].attributes.push_str(&value);
            }
        }
    }
}

/// Keeps cells in their columns, from the first that is copied. Empty ones
/// stand for those without text, and below a cell that spans several rows.
fn keep_columns(document: &HtmlDocument, lines: &mut [Vec<CopyTag>]) {
    /// No table is wider than this, but for one made to use up memory.
    const MOST: usize = 100;
    let mut columns: HashMap<NodeId, usize> = HashMap::new();
    let mut grids: HashSet<NodeId> = HashSet::new();
    let mut first: HashMap<NodeId, usize> = HashMap::new();
    for tags in &*lines {
        for tags in tags.windows(3).filter(|tags| tags[2].is_cell()) {
            // The rows of a table can have a grid of their own, as where a
            // style sheet makes its body a block that scrolls.
            let cell = document.get_node(tags[2].element);
            let grid = cell.and_then(|cell| cell.layout_parent.get());
            if let Some(grid) = grid.filter(|grid| grids.insert(*grid))
                && let Some(node) = document.get_node(grid)
                && let Some(element) = node.element_data()
                && let SpecialElementData::TableRoot(grid) = &element.special_data
            {
                let cells = grid.cells.iter();
                columns.extend(cells.map(|cell| (cell.node_id, usize::from(cell.column))));
            }
            let column = columns.get(&tags[2].element).copied().unwrap_or(0);
            let first = first.entry(tags[0].element).or_insert(column);
            *first = column.min(*first);
        }
    }
    let mut next: HashMap<NodeId, usize> = HashMap::new();
    for tags in lines {
        for index in 2..tags.len() {
            if tags[index].is_cell() {
                let (table, row) = (tags[index - 2].element, tags[index - 1].element);
                let next = next.entry(row).or_insert(first[&table]);
                let cell = &mut tags[index];
                let column = columns.get(&cell.element).copied().unwrap_or(*next);
                cell.empty_before = column.saturating_sub(*next).min(MOST);
                *next = (column + cell.columns).max(*next);
            }
        }
    }
}

/// The paragraph or heading a line is in, up to the item or cell `within`.
fn copied_paragraph(
    document: &HtmlDocument,
    root: NodeId,
    within: Option<NodeId>,
) -> Option<(NodeId, &'static str)> {
    let chain = document.node_chain(root).into_iter();
    chain.take_while(|id| Some(*id) != within).find_map(|id| {
        let node = document.get_node(id)?;
        let name = node.element_data()?.name.local.as_str();
        if name == "p" {
            // Without a gap around it, it is a line as any other. Outlook writes
            // gaps that don't show, of 0.0001pt.
            let margin = node.final_layout().margin;
            let has_gap = margin.top >= 1. || margin.bottom >= 1.;
            return Some((id, if has_gap { "p" } else { "div" }));
        }
        let heading = HEADINGS.into_iter().find(|heading| *heading == name)?;
        Some((id, heading))
    })
}

/// What encloses each copied line, from the outermost to what its text stands
/// in. As in web engines, what holds the whole copy stays behind, but for a
/// table, and for a list when several of its items or all of one are copied.
/// Part of a heading, an item or a paragraph is only words.
fn copied_blocks(document: &HtmlDocument, lines: &[CopiedLine]) -> Vec<Vec<CopyTag>> {
    let copied_letters: usize = lines.iter().map(CopiedLine::letters).sum();
    let is_whole = |element: NodeId| {
        let letters: usize = details::inline_roots(document)
            .into_iter()
            .filter(|&root| document.node_chain(root).contains(&element))
            .filter_map(|root| CopiedLine::new(document, root, 0..usize::MAX))
            .map(|line| line.letters())
            .sum();
        letters == copied_letters
    };
    let tables = copied_tables(document, lines);
    let mut blocks: Vec<_> = lines
        .iter()
        .map(|line| copy_blocks(document, &tables, line.root))
        .collect();
    keep_numbers(&mut blocks);
    keep_columns(document, &mut blocks);
    let first = blocks.first().cloned().unwrap_or_default();
    let mut around = blocks
        .iter()
        .map(|blocks| {
            let pairs = first.iter().zip(blocks);
            pairs.take_while(|(a, b)| a.is_same(b)).count()
        })
        .min()
        .unwrap_or(0);
    if let Some(table) = first[..around].iter().position(|tag| tag.name == "table") {
        around = table;
    }
    if let Some(tag) = first[..around].last()
        && tag.name == "li"
        && is_whole(tag.element)
    {
        around -= 1;
    }
    if let Some(tag) = first[..around].last()
        && matches!(tag.name, "ul" | "ol")
    {
        around -= 1;
    }
    for (blocks, line) in blocks.iter_mut().zip(lines) {
        blocks.drain(..around);
        let within = blocks.last().map(|tag| tag.element);
        // An item or cell can hold text of its own.
        let mut chain = document.node_chain(line.root).into_iter();
        let own = chain.find(|id| {
            let node = document.get_node(*id);
            node.is_some_and(|node| !node.is_anonymous())
        });
        if own == within
            && blocks
                .last()
                .is_some_and(|tag| tag.name == "li" || tag.is_cell())
        {
            continue;
        }
        let paragraph = copied_paragraph(document, line.root, within).filter(|&(element, name)| {
            lines.len() > 1 || !HEADINGS.contains(&name) || is_whole(element)
        });
        let is_heading = paragraph.is_some_and(|(_, name)| HEADINGS.contains(&name));
        blocks.push(if lines.len() > 1 || within.is_some() || is_heading {
            let (element, name) = paragraph.unwrap_or((line.root, "div"));
            let rtl = document.get_node(element).map(reads_rtl);
            CopyTag::with_text(element, name, rtl)
        } else {
            // It becomes part of the line it is pasted in, and names its
            // direction only where its letters don't tell.
            let outside: String = line
                .text
                .iter()
                .filter(|(_, source)| {
                    let tags = copy_tags(document, line.root, *source, &[]);
                    tags.iter().all(|tag| tag.name != "bdi")
                })
                .map(|(text, _)| text.as_str())
                .collect();
            let told = unicode_bidi::get_base_direction(outside.as_str());
            let is_told = (told == unicode_bidi::Direction::Rtl) == line.rtl;
            CopyTag::with_text(line.root, "span", (!is_told).then_some(line.rtl))
        });
    }
    blocks
}

fn is_bold(node: &blitz_dom::Node) -> bool {
    node.primary_styles()
        .is_some_and(|style| style.clone_font_weight().is_bold())
}

/// The links, marks and directions of the text in `source`, as they show in
/// `blocks`. The names of tags don't tell. Text from an editor can stand in a
/// `<b>` that isn't bold.
fn copy_tags(
    document: &HtmlDocument,
    root: NodeId,
    source: NodeId,
    blocks: &[CopyTag],
) -> Vec<CopyTag> {
    let mut tags: Vec<CopyTag> = Vec::new();
    let in_bold = blocks.iter().any(CopyTag::is_bold);
    let (mut was_bold, mut was_italic) = (in_bold, false);
    let weight = if in_bold { "span" } else { "strong" };
    // Words from a heading go into another line, without its weight.
    let is_words = blocks.iter().all(|tag| tag.name == "span");
    for id in document.node_chain(source).into_iter().rev() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        let (Some(element), Some(style)) = (node.element_data(), node.primary_styles()) else {
            continue;
        };
        let name = element.name.local.as_str();
        if id != root
            && style.clone_display().outside() == DisplayOutside::Inline
            && style.clone_unicode_bidi() != UnicodeBidi::Normal
        {
            tags.push(CopyTag::new(id, "bdi", Some(reads_rtl(node))));
        }
        let is_bold = is_bold(node);
        let is_italic = style.clone_font_style() != FontStyle::NORMAL;
        let lines = style.clone_text_decoration_line();
        if is_bold == in_bold {
            tags.retain(|tag| tag.name != weight);
        }
        if !is_italic {
            tags.retain(|tag| tag.name != "em");
        }
        let is_heading = is_words && (name == "th" || HEADINGS.contains(&name));
        // A link has its line.
        let is_link = name == "a" || tags.iter().any(|tag| tag.name == "a");
        for (mark, is_on) in [
            (
                weight,
                is_bold != in_bold && is_bold != was_bold && !is_heading,
            ),
            ("em", is_italic && !was_italic),
            (
                "u",
                lines.contains(TextDecorationLine::UNDERLINE) && !is_link,
            ),
            ("s", lines.contains(TextDecorationLine::LINE_THROUGH)),
            ("code", matches!(name, "code" | "kbd" | "samp" | "tt")),
        ] {
            if is_on {
                let mut tag = CopyTag::new(id, mark, None);
                if mark == "span" {
                    tag.attributes = r#" style="font-weight:normal""#.to_owned();
                }
                tags.push(tag);
            }
        }
        (was_bold, was_italic) = (is_bold, is_italic);
        if name == "a"
            && let Some(url) = node.data.attr(local_name!("href")).and_then(browser_url)
        {
            // In a cell, a link can stand in another.
            tags.retain(|tag| tag.name != "a");
            let mut link = CopyTag::new(id, "a", None);
            link.attributes.push_str(r#" href=""#);
            append_escaped(&mut link.attributes, &url);
            link.attributes.push('"');
            tags.push(link);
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
        let mut lines: Vec<_> = doc
            .get_text_selection_ranges()
            .into_iter()
            .filter_map(|(root, start, end)| CopiedLine::new(doc, root, start..end))
            .collect();
        if let [line] = &mut lines[..] {
            line.trim_end();
        }
        let all_blocks = copied_blocks(doc, &lines);
        let mut html = String::new();
        let mut open: Vec<CopyTag> = Vec::new();
        let mut last = Vec::new();
        for (line, blocks) in lines.iter().zip(&all_blocks) {
            let holders: Vec<_> = blocks.iter().map(|tag| tag.element).collect();
            // In the same paragraph, item or cell nothing else ends the line.
            let mut breaks_line = holders == last && !html.ends_with("<br>");
            last = holders;
            let rtl = blocks.last().and_then(|tag| tag.rtl);
            for (text, source) in &line.text {
                // A direction boundary or a link can enclose several styles,
                // and a list several lines. Keep its scope intact across
                // those changes.
                let mut tags = blocks.clone();
                if rtl.is_some_and(|rtl| rtl != line.rtl) {
                    tags.push(CopyTag::new(line.root, "bdi", Some(line.rtl)));
                }
                tags.extend(copy_tags(doc, line.root, *source, blocks));
                let pairs = open.iter().zip(&tags);
                let common = pairs.take_while(|(a, b)| a.is_same(b)).count();
                for tag in open[common..].iter().rev() {
                    tag.close(&mut html);
                }
                if std::mem::take(&mut breaks_line) {
                    html.push_str("<br>");
                }
                for tag in &tags[common..] {
                    tag.open(&mut html);
                }
                open = tags;
                for (index, text) in text.split('\n').enumerate() {
                    if index > 0 {
                        html.push_str("<br>");
                    }
                    append_escaped(&mut html, text);
                }
            }
        }
        for tag in open.iter().rev() {
            tag.close(&mut html);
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
