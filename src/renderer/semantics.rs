use super::*;
use crate::email_document::append_escaped;
use style::computed_values::{unicode_bidi::T as UnicodeBidi, visibility::T as Visibility};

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
    text_under(document, document.root_node().id, true)
}
/// The text under `root` that the reader shows.
pub(super) fn subtree_text(document: &HtmlDocument, root: NodeId) -> String {
    text_under(document, root, false)
}
fn text_under(document: &HtmlDocument, root: NodeId, closed_sections: bool) -> String {
    let mut output = String::new();
    let mut stack = vec![(root, false, false)];
    while let Some((id, end, pre)) = stack.pop() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        if metadata(node)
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

impl GpuEmailRenderer {
    pub fn reader_items(&self) -> Vec<crate::ReaderItem> {
        let Some(email) = &self.email else {
            return vec![];
        };
        let sections = details::sections(&email.document);
        let mut items = Vec::new();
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
                items.push(crate::ReaderItem {
                    name: subtree_text(&email.document, id).into(),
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
        let shown = subtree_text(&email.document, email.document.root_node().id);
        if !shown.is_empty() {
            // Mixed inline/block containers can leave visible text in an
            // anonymous layout box with no semantic element of its own. A
            // reader projection built only from retained element layouts
            // would silently omit that text. Try the laid-out paragraphs
            // (including anonymous ones) before falling back to plain text.
            let complete = |rows: &[crate::ReaderItem]| {
                rows.iter()
                    .filter(|item| item.url.is_empty())
                    .flat_map(|item| item.name.as_str().split_whitespace())
                    .eq(shown.split_whitespace())
            };
            if !complete(&items) {
                items.retain(|item| !item.url.is_empty() || item.kind == "section");
                let mut paragraphs: Vec<_> = self
                    .unit_order
                    .iter()
                    .filter_map(|&id| {
                        let inline = text::inline(&email.document, id)?;
                        let name = inline.document_text(0..inline.text.len())?;
                        (!name.trim().is_empty()).then(|| crate::ReaderItem {
                            name: name.as_ref().into(),
                            rtl: inline.layout.is_rtl(),
                            kind: "text".into(),
                            ..Default::default()
                        })
                    })
                    .collect();
                if !complete(&paragraphs) {
                    // Image descriptions and list markers may have no layout
                    // text. Keep them and resolve each line independently.
                    paragraphs = shown
                        .lines()
                        .filter(|s| !s.trim().is_empty())
                        .map(|line| crate::ReaderItem {
                            rtl: unicode_bidi::get_base_direction(line)
                                == unicode_bidi::Direction::Rtl,
                            name: line.into(),
                            kind: "text".into(),
                            ..Default::default()
                        })
                        .collect();
                }
                paragraphs.append(&mut items);
                return paragraphs;
            }
        }
        items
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
    /// The attachment that the image at a point shows, when it is one of
    /// the message's own: the core names it on each image it draws in.
    pub fn image_at(&self, x: f32, y: f32) -> Option<i64> {
        let email = self.email.as_ref()?;
        let hit = email.document.hit(x / self.zoom, y / self.zoom)?;
        let node = email.document.get_node(hit.node_id)?;
        if !node.data.is_element_with_tag_name(&local_name!("img")) {
            return None;
        }
        node.data
            .attr(blitz_dom::LocalName::from(
                flectar_mail_core::mime::IMAGE_ATTACHMENT_ATTRIBUTE,
            ))?
            .parse()
            .ok()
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

impl GpuEmailRenderer {
    pub fn failed_images(&self) -> i32 {
        let Some(email) = &self.email else {
            return 0;
        };
        let ledger = self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut count = 0;
        email.document.visit(|id, node| {
            let Some(element) = node.element_data() else {
                return;
            };
            if element.name.local.as_str() != "img"
                || element.raster_image_data().is_some()
                || email
                    .document
                    .node_chain(id)
                    .iter()
                    .any(|id| email.document.get_node(*id).is_some_and(excluded))
            {
                return;
            }
            let source = node.data.attr(local_name!("src")).unwrap_or("");
            if !matches!(
                ledger.get(&crate::remote::resource_key(email.document.id(), source)),
                Some(crate::remote::ResourceState::Loading | crate::remote::ResourceState::Blocked)
            ) {
                count += 1;
            }
        });
        count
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
            if let Some(raster) = raster
                && let Some(data) =
                    encoded(raster.data.data(), raster.pixel_width, raster.pixel_height)
            {
                let width = raster.width;
                let picture = crate::email_document::Picture { data, width };
                pictures.insert(source.to_owned(), picture);
            }
        });
        pictures
    }

    pub fn image_placeholders(&self) -> Vec<crate::ReaderImage> {
        let Some(email) = &self.email else {
            return vec![];
        };
        let ledger = self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut items = Vec::new();
        email.document.visit(|id, node| {
            if !visible(node)
                || email
                    .document
                    .node_chain(id)
                    .iter()
                    .any(|id| email.document.get_node(*id).is_some_and(excluded))
            {
                return;
            }
            let Some(element) = node.element_data() else {
                return;
            };
            if element.name.local.as_str() != "img" || element.raster_image_data().is_some() {
                return;
            }
            let pos = node.absolute_position(0.0, 0.0);
            let size = node.final_layout().size;
            if size.width < 4.0 || size.height < 4.0 {
                return;
            }
            let source = node.data.attr(local_name!("src")).unwrap_or("");
            let state = match ledger.get(&crate::remote::resource_key(email.document.id(), source))
            {
                Some(crate::remote::ResourceState::Loading) => "loading",
                Some(crate::remote::ResourceState::Blocked) => "blocked",
                Some(crate::remote::ResourceState::Limited) => "limited",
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
            let mut open: Vec<(NodeId, CopyTag)> = Vec::new();
            let before = html.len();
            for (range, source) in text::spans(inline, start..end) {
                if !doc.get_node(source).is_some_and(visible) {
                    continue;
                }
                let Some(content) = inline.document_text(range).filter(|s| !s.is_empty()) else {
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
