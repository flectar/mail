#[path = "rich_compose/as_you_type.rs"]
mod as_you_type;
pub(crate) use as_you_type::Markdown;
#[path = "rich_compose/find.rs"]
mod find;
#[path = "rich_compose/paragraph.rs"]
pub(crate) mod paragraph;
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
pub(crate) use paragraph::{Alignment, HtmlPurpose, ParagraphDirection, ParagraphStyle};
use paragraph::{HtmlParagraph, valid_offset};
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{HashSet, VecDeque},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub(crate) const BOLD: u8 = 1 << 0;
pub(crate) const ITALIC: u8 = 1 << 1;
pub(crate) const UNDERLINE: u8 = 1 << 2;
pub(crate) const STRIKE: u8 = 1 << 3;
pub(crate) const CODE: u8 = 1 << 4;
/// What starts each line of a quote block in the document's text.
pub(crate) const QUOTE_MARKER: &str = "│ ";
/// Marks HTML the composer copied, which pastes back as it was.
const COPIED_MARK: &str = "<!--flectar-mail-composer-->";

/// HTML the composer copied, without the mark that says so, for a translation
/// service, which keeps no comments (#240).
pub(crate) fn without_copied_mark(html: &str) -> &str {
    html.strip_prefix(COPIED_MARK).unwrap_or(html)
}

/// HTML the composer copied, marked so, which pastes back as it was.
pub(crate) fn marked_as_copied(html: &str) -> String {
    format!("{COPIED_MARK}{html}")
}
/// The line a signature starts under, after a blank line, as mail has long marked them.
pub(crate) const SIGNATURE_SEPARATOR: &str = "\n\n-- \n";
/// What a signature starts after without the separator line.
const SIGNATURE_GAP: &str = "\n\n";
/// Holds the place of an image or a layout block in the text, as the object replacement
/// character does in other rich text: its style carries what it holds.
pub(crate) const OBJECT_PLACEHOLDER: char = '\u{fffc}';
/// Images larger than this, in pixels across or down, aren't taken.
const MAX_IMAGE_SIDE: u32 = 16_384;
/// The narrowest an image can be made to show, in CSS pixels.
const MIN_IMAGE_WIDTH: u32 = 16;

fn next_image_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// An image in the text, as the file it goes out as.
#[derive(Clone, Debug)]
pub(crate) struct InlineImage {
    /// Tells this image from others, also when two hold the same file.
    pub(crate) id: u64,
    pub(crate) data: Arc<[u8]>,
    pub(crate) mime_type: &'static str,
    /// Its size in pixels.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The width it's shown at in CSS pixels, when it isn't its own.
    pub(crate) shown_width: Option<u32>,
    /// What it shows, for readers who can't see it.
    pub(crate) alt: Arc<str>,
    /// Where it is, for a picture on the web in a draft another app wrote. The composer never
    /// loads it: a box shows in its place, and its address goes out as it was.
    pub(crate) on_the_web: Option<Arc<WebPicture>>,
}

/// A picture on the web, with the size its HTML gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WebPicture {
    src: String,
    width: Option<u32>,
    height: Option<u32>,
}

/// The file a `data:` URI holds in base64, which may be broken into lines, as browsers read it.
pub(crate) fn data_uri_file(uri: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let (start, encoded) = uri.split_once(',')?;
    let start = start.to_ascii_lowercase();
    if !start.starts_with("data:") || !start.ends_with(";base64") {
        return None;
    }
    let mut encoded = std::borrow::Cow::from(encoded);
    if encoded.bytes().any(|byte| byte.is_ascii_whitespace()) {
        encoded
            .to_mut()
            .retain(|character| !character.is_ascii_whitespace());
    }
    base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .ok()
}

impl InlineImage {
    /// The image a PNG, JPEG, GIF or WebP file holds, or `None` for anything else.
    pub(crate) fn from_file_bytes(data: impl Into<Arc<[u8]>>, alt: &str) -> Option<Self> {
        use image::{ImageDecoder, metadata::Orientation};
        let data: Arc<[u8]> = data.into();
        let (mime_type, width, height) = {
            let reader = image::ImageReader::new(std::io::Cursor::new(data.as_ref()))
                .with_guessed_format()
                .ok()?;
            let mime_type = match reader.format()? {
                image::ImageFormat::Png => "image/png",
                image::ImageFormat::Jpeg => "image/jpeg",
                image::ImageFormat::Gif => "image/gif",
                image::ImageFormat::WebP => "image/webp",
                _ => return None,
            };
            let mut decoder = reader.into_decoder().ok()?;
            let (width, height) = decoder.dimensions();
            // A photo turned on its side by the camera shows upright, as readers show it.
            match decoder.orientation() {
                Ok(
                    Orientation::Rotate90
                    | Orientation::Rotate270
                    | Orientation::Rotate90FlipH
                    | Orientation::Rotate270FlipH,
                ) => (mime_type, height, width),
                _ => (mime_type, width, height),
            }
        };
        if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
            return None;
        }
        Some(Self {
            id: next_image_id(),
            data,
            mime_type,
            width,
            height,
            shown_width: None,
            alt: alt.into(),
            on_the_web: None,
        })
    }

    /// A picture on the web at `src`, which its HTML shows at a size it may give. `None` for
    /// any other address, and for one too small to see.
    pub(crate) fn on_the_web(
        src: &str,
        alt: &str,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Option<Self> {
        let src = crate::compose_paste::web_picture(src)?;
        if width.is_some_and(|width| width <= 2) || height.is_some_and(|height| height <= 2) {
            return None;
        }
        let (box_width, box_height) = Self::box_size(width, height);
        Some(Self {
            id: next_image_id(),
            data: Arc::from([]),
            mime_type: "",
            width: box_width,
            height: box_height,
            shown_width: None,
            alt: alt.into(),
            on_the_web: Some(Arc::new(WebPicture {
                src: src.to_owned(),
                width,
                height,
            })),
        })
    }

    /// The size of the box for a picture on the web, whose HTML may leave out a side.
    pub(crate) fn box_size(width: Option<u32>, height: Option<u32>) -> (u32, u32) {
        let (width, height) = match (width, height) {
            (Some(width), Some(height)) => (width, height),
            (Some(width), None) => (width, (width / 2).clamp(24, 240)),
            (None, Some(height)) => (height.saturating_mul(3) / 2, height),
            (None, None) => (160, 80),
        };
        (width.clamp(1, 4096), height.clamp(1, 4096))
    }

    /// The image a `data:` URI holds, as the composer writes them.
    pub(crate) fn from_data_uri(uri: &str, alt: &str) -> Option<Self> {
        Self::from_file_bytes(data_uri_file(uri)?, alt)
    }

    /// Its size as shown, in CSS pixels.
    pub(crate) fn shown_size(&self) -> (u32, u32) {
        let width = self.shown_width.unwrap_or(self.width).max(1);
        let height =
            (u64::from(self.height) * u64::from(width) / u64::from(self.width.max(1))).max(1);
        (width, u32::try_from(height).unwrap_or(u32::MAX))
    }

    /// What plain text shows in its place.
    fn description(&self) -> String {
        if self.alt.trim().is_empty() {
            "[image]".to_owned()
        } else {
            format!("[image: {}]", self.alt.trim())
        }
    }
}

/// The sizes an image can show at. Each changes only how wide it shows: the file stays as it
/// is, so readers who zoom in still see all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageSize {
    Small,
    Medium,
    Large,
    Original,
}

impl ImageSize {
    pub(crate) const ALL: [Self; 4] = [Self::Small, Self::Medium, Self::Large, Self::Original];

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|size| size.name() == name)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
            Self::Original => "original",
        }
    }

    /// Its width in CSS pixels. A message's text is often about 600 pixels wide, so large
    /// fills it, medium takes half, and small a quarter.
    fn width(self) -> Option<u32> {
        match self {
            Self::Small => Some(160),
            Self::Medium => Some(320),
            Self::Large => Some(640),
            Self::Original => None,
        }
    }

    /// Whether an image `natural` pixels wide can show smaller at this size. Images never
    /// grow past their own size.
    pub(crate) fn fits(self, natural: u32) -> bool {
        self.width().is_none_or(|width| width < natural)
    }

    /// The size `image` shows at, when it's one of these.
    pub(crate) fn of(image: &InlineImage) -> Option<Self> {
        match image.shown_width {
            None => Some(Self::Original),
            Some(width) => Self::ALL
                .into_iter()
                .find(|size| size.width() == Some(width)),
        }
    }
}

impl PartialEq for InlineImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.shown_width == other.shown_width && self.alt == other.alt
    }
}

impl Eq for InlineImage {}

/// A part of the text kept in the layout it came with, such as a signature laid out in a table
/// with a logo beside its text, which the text's own lines and styles can't hold (#549). It
/// shows and goes out as its HTML lays it out, as one piece of the text, the way a picture
/// does, and editing it as text takes it apart into lines.
#[derive(Debug)]
pub(crate) struct LayoutBlock {
    /// Tells this block from others, also when two hold the same HTML.
    pub(crate) id: u64,
    /// Its HTML, cleaned as signatures are: formatting, layout and pictures of its own.
    pub(crate) html: Arc<str>,
}

impl LayoutBlock {
    /// The block `html` lays out, cleaned, or `None` when nothing in it shows. Every block is
    /// made here, so none holds HTML that wasn't cleaned, wherever it came from: the
    /// clipboard, a signature, a draft, or a translation service.
    pub(crate) fn new(html: &str) -> Option<Self> {
        Self::cleaned(flectar_mail_core::signatures::sanitize_html(html))
    }

    /// [`Self::new`] for a part of a draft, whose pictures on the web keep their addresses.
    pub(crate) fn of_draft(html: &str) -> Option<Self> {
        Self::cleaned(flectar_mail_core::signatures::sanitize_draft_html(html))
    }

    fn cleaned(html: String) -> Option<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        // A horizontal line shows, though it holds no text, and so does the box of a picture
        // on the web.
        if crate::compose_paste::styled_text(&html, &CharacterStyle::default()).is_none()
            && !html.contains("<hr")
            && !html.contains("<img")
        {
            return None;
        }
        Some(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            html: html.into(),
        })
    }

    /// Its text and styles, matched to a message whose default text style is `base`: what
    /// editing it as text leaves.
    pub(crate) fn styled_text(
        &self,
        base: &CharacterStyle,
    ) -> Option<(String, Vec<ComposeStyleRun>)> {
        crate::compose_paste::styled_text(&self.html, base)
    }

    /// Whether `other` holds the same words, links and pictures, though its HTML may have been
    /// written anew on its way.
    fn reads_as(&self, other: &Self) -> bool {
        if self.html == other.html {
            return true;
        }
        let document = |block: &Self| {
            let (text, styles) = block.styled_text(&CharacterStyle::default())?;
            Some(RichComposeDocument {
                text,
                styles,
                ..RichComposeDocument::default()
            })
        };
        document(self)
            .zip(document(other))
            .is_some_and(|(own, other)| {
                let end = own.text.trim_end().len();
                own.reads_as_before(end, &other, false)
                    .is_some_and(|start| own.text[..start].trim().is_empty())
            })
    }

    /// Its HTML to edit by hand, with each picture it holds referred to as `cid:pictureN` in
    /// place of its file, as mail refers to the pictures a message carries, and those files in
    /// order, for [`with_pictures_restored`] to put back.
    pub(crate) fn html_to_edit(&self) -> (String, Vec<String>) {
        let mut pictures: Vec<String> = Vec::new();
        let html = crate::compose_paste::with_picture_sources(&self.html, |src| {
            src.starts_with("data:").then(|| {
                let index = match pictures.iter().position(|picture| picture == src) {
                    Some(index) => index,
                    None => {
                        pictures.push(src.to_owned());
                        pictures.len() - 1
                    }
                };
                format!("cid:picture{}", index + 1)
            })
        });
        (html, pictures)
    }

    /// Its text as plain text, each link followed by its address where its text doesn't show
    /// it, and each picture as its description, or as its alt text alone when `described` is
    /// false.
    fn plain_text(&self, described: bool) -> String {
        self.styled_text(&CharacterStyle::default())
            .map(|(text, runs)| plain_text_of(&text, &runs, described, 0).0)
            .unwrap_or_default()
    }
}

impl PartialEq for LayoutBlock {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for LayoutBlock {}

/// `html` written by hand for a layout block, with the pictures [`LayoutBlock::html_to_edit`]
/// referred to as `cid:pictureN` back in it. A reference to no picture stays as it is, which
/// cleaning the block takes out.
pub(crate) fn with_pictures_restored(html: &str, pictures: &[String]) -> String {
    crate::compose_paste::with_picture_sources(html, |src| {
        let number: usize = src.strip_prefix("cid:picture")?.parse().ok()?;
        pictures.get(number.checked_sub(1)?).cloned()
    })
}

/// What an object placeholder holds in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Embed {
    Image(Arc<InlineImage>),
    Layout(Arc<LayoutBlock>),
}

/// What pasting does with HTML that lays its text out in a way the text's lines can't hold,
/// such as in a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PastedLayout {
    /// The text goes in in the message's formatting, as Merge Formatting does in word
    /// processors: what's pasted into a message.
    Merge,
    /// It goes in as a layout block that keeps it: what's pasted into a signature, whose look
    /// is the point of it (#549).
    Keep,
}

/// `text` with its quote blocks written as plain-text mail quotes, in lines
/// that start with `>`, for the plain-text part of a message being sent.
pub(crate) fn with_plain_text_quotes(text: &str) -> String {
    with_plain_text_quotes_at(text, 0).0
}

/// [`with_plain_text_quotes`], with where `offset` in `text` lands in it. A
/// line in a quote block takes one more `>` than the marks it already has,
/// with no space between them, as format=flowed reads quote levels (RFC
/// 3676 section 4.5).
fn with_plain_text_quotes_at(text: &str, offset: usize) -> (String, usize) {
    let mut plain = String::with_capacity(text.len());
    let mut mapped = None;
    let mut at = 0;
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            plain.push('\n');
            at += 1;
        }
        let start = plain.len();
        match line.strip_prefix(QUOTE_MARKER) {
            Some(rest) => {
                let (depth, content) = flectar_mail_core::mime::flowed::quote_marks(rest);
                plain.extend(std::iter::repeat_n('>', depth + 1));
                if !content.is_empty() {
                    plain.push(' ');
                    plain.push_str(content);
                }
                if mapped.is_none() && (at..=at + line.len()).contains(&offset) {
                    // Within the marks lands after them, within the text where
                    // the same text is.
                    let skipped = line.len() - content.len();
                    mapped =
                        Some(plain.len() - content.len() + (offset - at).saturating_sub(skipped));
                }
            }
            None => {
                plain.push_str(line);
                if mapped.is_none() && (at..=at + line.len()).contains(&offset) {
                    mapped = Some(start + offset - at);
                }
            }
        }
        at += line.len();
    }
    let mapped = mapped.unwrap_or(plain.len());
    (plain, mapped)
}
const MAX_HISTORY: usize = 128;
/// Text edits kept for following positions through them, such as misspelled words found in
/// the text as it was when a check began.
const MAX_TEXT_CHANGES: usize = 64;
// The most recent edit remains undoable even when one transaction exceeds this limit.
const MAX_HISTORY_BYTES: usize = 32 * 1024 * 1024;
const MAX_TYPING_GROUP_BYTES: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CharacterStyle {
    pub(crate) marks: u8,
    /// An isolated span in pasted HTML, such as a time in a different script.
    pub(crate) inline_direction: Option<ParagraphDirection>,
    pub(crate) link: Option<Arc<str>>,
    /// The link was made from a web address typed in the text, and follows it as it's edited.
    pub(crate) link_is_auto: bool,
    /// The text color, or none for the reader's own.
    pub(crate) color: Option<Rgb>,
    /// The color behind the text.
    pub(crate) highlight: Option<Rgb>,
    pub(crate) size: TextSize,
    pub(crate) family: FontFamily,
    /// Shared by every run of a paragraph, including its marker and separator.
    pub(crate) paragraph: ParagraphStyle,
    /// The image or layout block an object placeholder holds.
    pub(crate) embed: Option<Embed>,
    /// The heading level of the paragraph the character is in, 1 to 3, or 0 for body text,
    /// which all of its characters share, as they share its alignment. List items are body
    /// text.
    pub(crate) heading: u8,
}

/// The heading levels the composer offers.
pub(crate) const MAX_HEADING: u8 = 3;

/// The size a heading's text shows at against normal text, as readers show `<h1>` to `<h3>`.
pub(crate) fn heading_scale(level: u8) -> f32 {
    match level {
        1 => 2.0,
        2 => 1.5,
        3 => 1.17,
        _ => 1.0,
    }
}

impl CharacterStyle {
    /// The image an object placeholder in this style shows.
    pub(crate) fn image(&self) -> Option<&Arc<InlineImage>> {
        match &self.embed {
            Some(Embed::Image(image)) => Some(image),
            _ => None,
        }
    }

    /// The layout block an object placeholder in this style holds.
    pub(crate) fn layout(&self) -> Option<&Arc<LayoutBlock>> {
        match &self.embed {
            Some(Embed::Layout(block)) => Some(block),
            _ => None,
        }
    }
}

/// A color as `0xRRGGBB`.
pub(crate) type Rgb = u32;

/// The text sizes the composer offers. Mail goes out with CSS size keywords, as other
/// composers' `<font size>` steps do, so each reader scales them from their own normal size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TextSize {
    Small,
    #[default]
    Normal,
    Large,
    Huge,
}

impl TextSize {
    pub(crate) const ALL: [Self; 4] = [Self::Small, Self::Normal, Self::Large, Self::Huge];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Normal => "normal",
            Self::Large => "large",
            Self::Huge => "huge",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|size| size.name() == name)
    }

    /// The CSS keyword sent for it: 13, 24 and 32 pixels against the usual 16, as `<font
    /// size>` 2, 5 and 6 are.
    fn css(self) -> Option<&'static str> {
        match self {
            Self::Small => Some("small"),
            Self::Normal => None,
            Self::Large => Some("x-large"),
            Self::Huge => Some("xx-large"),
        }
    }

    fn from_css(value: &str) -> Option<Self> {
        [Self::Small, Self::Large, Self::Huge]
            .into_iter()
            .find(|size| size.css() == Some(value))
    }

    /// Its size against normal text, as the keywords it's sent with are.
    pub(crate) fn scale(self) -> f32 {
        match self {
            Self::Small => 13.0 / 16.0,
            Self::Normal => 1.0,
            Self::Large => 1.5,
            Self::Huge => 2.0,
        }
    }
}

/// The font families the composer offers: none, which leaves each reader their own font as
/// plain text does; a serif or monospace one, sent with the font lists Thunderbird uses; or a
/// font installed on the device, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum FontFamily {
    #[default]
    Default,
    Serif,
    Monospace,
    /// A font by its family name, one `FontFamily::named` accepts. It's sent with a generic
    /// family after it, for readers who don't have it.
    Named(Arc<str>),
}

/// The longest font name the composer takes. Installed families' names are far shorter.
const MAX_FONT_NAME_CHARS: usize = 100;

/// CSS's generic families and keywords, which aren't the names of fonts, and the composer's
/// own `default`.
const RESERVED_FONT_NAMES: [&str; 19] = [
    "default",
    "serif",
    "sans-serif",
    "monospace",
    "cursive",
    "fantasy",
    "system-ui",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
    "math",
    "emoji",
    "fangsong",
    "inherit",
    "initial",
    "unset",
    "revert",
    "revert-layer",
];

impl FontFamily {
    /// What settings and the toolbar call it: `default`, `serif`, `monospace`, or a font's
    /// own name.
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Default => "default",
            Self::Serif => "serif",
            Self::Monospace => "monospace",
            Self::Named(name) => name,
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "default" => Some(Self::Default),
            "serif" => Some(Self::Serif),
            "monospace" => Some(Self::Monospace),
            _ => Self::named(name),
        }
    }

    /// The font with the family name `name`, or `None` for a name the composer can't write
    /// into a style attribute as it is: empty, padded with spaces, over 100 characters, a CSS
    /// keyword, or with control characters or any of `"&'\,;<>{}`.
    pub(crate) fn named(name: &str) -> Option<Self> {
        let usable = !name.is_empty()
            && name.trim() == name
            && name.chars().count() <= MAX_FONT_NAME_CHARS
            && !name.chars().any(|character| {
                character.is_control()
                    || matches!(
                        character,
                        '"' | '&' | '\'' | '\\' | ',' | ';' | '<' | '>' | '{' | '}'
                    )
            })
            && !RESERVED_FONT_NAMES
                .iter()
                .any(|reserved| reserved.eq_ignore_ascii_case(name));
        usable.then(|| Self::Named(name.into()))
    }

    /// Sorts a font list by its first font: serif, monospace, or else the reader's own.
    pub(crate) fn classify(value: &str) -> Self {
        let first = value
            .split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .trim_matches(['"', '\''])
            .to_ascii_lowercase();
        const MONOSPACE: [&str; 17] = [
            "monospace",
            "courier",
            "consolas",
            "menlo",
            "monaco",
            "lucida console",
            "source code",
            "fira code",
            "fira mono",
            "roboto mono",
            "sf mono",
            "ubuntu mono",
            "cascadia",
            "jetbrains mono",
            "andale mono",
            "dejavu sans mono",
            "liberation mono",
        ];
        const SERIF: [&str; 16] = [
            "serif",
            "times",
            "georgia",
            "garamond",
            "cambria",
            "palatino",
            "book antiqua",
            "baskerville",
            "didot",
            "bodoni",
            "constantia",
            "century schoolbook",
            "liberation serif",
            "noto serif",
            "dejavu serif",
            "merriweather",
        ];
        if MONOSPACE.iter().any(|name| first.contains(name))
            || (first.contains("mono") && !first.contains("monotype"))
        {
            Self::Monospace
        } else if !first.contains("sans")
            && (first
                .split(|character: char| !character.is_alphanumeric())
                .any(|word| word == "serif")
                || SERIF
                    .iter()
                    .any(|name| first == *name || first.starts_with(&format!("{name} "))))
        {
            Self::Serif
        } else {
            Self::Default
        }
    }

    /// The generic family a named font is sent with, for readers without it: monospace or
    /// serif when its name says so, as pasted fonts are sorted, or else sans-serif.
    fn fallback(name: &str) -> &'static str {
        match Self::classify(name) {
            Self::Monospace => "monospace",
            Self::Serif => "serif",
            _ => "sans-serif",
        }
    }

    fn css(&self) -> Option<Cow<'static, str>> {
        match self {
            Self::Default => None,
            Self::Serif => Some(Cow::Borrowed("Times New Roman, Times, serif")),
            Self::Monospace => Some(Cow::Borrowed("Courier New, Courier, monospace")),
            Self::Named(name) => Some(Cow::Owned(format!("'{name}', {}", Self::fallback(name)))),
        }
    }

    fn from_css(value: &str) -> Option<Self> {
        // A saved signature comes back as its cleaner writes CSS, with spaces around commas.
        let parts = value.split(',').map(str::trim).collect::<Vec<_>>();
        let value = parts.join(", ");
        if let Some(family) = [Self::Serif, Self::Monospace]
            .into_iter()
            .find(|family| family.css().as_deref() == Some(value.as_str()))
        {
            return Some(family);
        }
        // A named font and its generic family. A cleaner may write the name in double
        // quotes, or in none. Any family the composer sends one with will do, so a font
        // stays when how names are sorted changes.
        let [name, generic] = parts[..] else {
            return None;
        };
        let name = ["'", "\""]
            .into_iter()
            .find_map(|quote| name.strip_prefix(quote)?.strip_suffix(quote))
            .unwrap_or(name);
        if !["sans-serif", "serif", "monospace"].contains(&generic) {
            return None;
        }
        Self::named(name)
    }
}

/// `#rrggbb` as a color.
fn parse_rgb(value: &str) -> Option<Rgb> {
    let hex = value.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| Rgb::from_str_radix(hex, 16).ok())
        .flatten()
}

/// A color as CSS writes it in mail: `#rrggbb`, which every reader takes.
pub(crate) fn css_rgb(color: Rgb) -> String {
    format!("#{color:06x}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ComposeStyleRun {
    pub(crate) range: Range<usize>,
    pub(crate) style: CharacterStyle,
}

#[derive(Clone, Debug)]
struct Snapshot {
    text: String,
    styles: Vec<ComposeStyleRun>,
    empty_paragraph: Option<ParagraphStyle>,
    typing_style: CharacterStyle,
    typing_override: Option<usize>,
    selection: (i32, i32),
}

#[derive(Clone, Debug)]
struct EditFragment {
    text: Arc<str>,
    span_len: usize,
    empty_paragraph: Option<ParagraphStyle>,
    styles: Vec<ComposeStyleRun>,
}

struct StyleEditBefore {
    fragment: EditFragment,
    typing_style: CharacterStyle,
    typing_override: Option<usize>,
    selection: (i32, i32),
}

#[derive(Clone, Debug)]
struct EditTransaction {
    start: usize,
    before: EditFragment,
    after: EditFragment,
    before_typing_style: CharacterStyle,
    after_typing_style: CharacterStyle,
    before_typing_override: Option<usize>,
    after_typing_override: Option<usize>,
    before_selection: (i32, i32),
    after_selection: (i32, i32),
    retained_bytes: usize,
    /// Set by [`RichComposeDocument::mark_last_edit`].
    mark: Option<EditMark>,
}

/// An edit someone wants to follow through undo and redo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditMark(u64);

/// Where a marked edit stands in the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditState {
    Applied,
    Undone,
    /// It can no longer be undone or redone.
    Gone,
}

/// One edit of the text: the bytes from `start` to `old_end` became those from `start` to
/// `new_end`, making `revision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TextChange {
    revision: u64,
    start: usize,
    old_end: usize,
    new_end: usize,
}

/// Where a range of the text as it was at some revision is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Followed {
    /// No edit since then reached it.
    Kept(Range<usize>),
    /// No edit reached it, but one started or ended right at its edge, so what borders it
    /// may have changed.
    Bordered(Range<usize>),
    /// An edit changed it, or the revision is too old to follow.
    Lost,
}

/// Estimated bytes owned by the document and its history. This excludes
/// allocator overhead, temporary edit buffers, renderer state, and process RAM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ComposeMemoryUsage {
    pub(crate) text_capacity: usize,
    pub(crate) style_run_bytes: usize,
    pub(crate) link_bytes: usize,
    pub(crate) undo_bytes: usize,
    pub(crate) redo_bytes: usize,
    pub(crate) total_bytes: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveMarks {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    /// The text color all of the selection shares, which may be none, or nothing when it
    /// mixes several.
    pub(crate) color: Option<Option<Rgb>>,
    pub(crate) highlight: Option<Option<Rgb>>,
    /// The size all of the selection has, or none when it has several.
    pub(crate) size: Option<TextSize>,
    pub(crate) family: Option<FontFamily>,
    /// Paragraph choices at the start of the selection.
    pub(crate) align: Alignment,
    pub(crate) direction: ParagraphDirection,
    /// The physical edge shown by the toolbar when alignment follows the text.
    pub(crate) auto_align_right: bool,
    /// There's no text to follow yet, so it is where the interface starts.
    pub(crate) starts_empty: bool,
    /// Whether the selection starts in an item of a bulleted or numbered list, where Tab
    /// and Shift+Tab move it in and out.
    pub(crate) list: bool,
    /// How many steps in the paragraph the selection starts in is.
    pub(crate) indent: usize,
    /// The heading level of the paragraph the selection starts in, or 0.
    pub(crate) heading: u8,
}

impl ActiveMarks {
    /// Whether automatic alignment is on the right, in an interface that reads that way.
    pub(crate) fn auto_aligns_right(&self, interface_right_to_left: bool) -> bool {
        self.auto_align_right || self.starts_empty && interface_right_to_left
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComposeSelection {
    pub start: i32,
    pub end: i32,
}

/// Rich formatting state for the native composer.
///
/// The editable string never contains markup. Styles are retained as merged
/// UTF-8 byte ranges and exposed to the cosmic-text layout surface. Slint's
/// hidden TextInput is only the platform IME/clipboard
/// bridge; it is not used to position visible text, selection, or the caret.
#[derive(Default)]
pub struct RichComposeDocument {
    text: String,
    styles: Vec<ComposeStyleRun>,
    /// An empty final paragraph follows the preceding separator until formatted.
    /// Its own choice must outlive the caret, even though it has no style runs.
    empty_paragraph: Option<ParagraphStyle>,
    typing_style: CharacterStyle,
    typing_override: Option<usize>,
    /// The font and size of the default text style from Settings, which an empty message starts
    /// in and removing formatting returns to.
    base: CharacterStyle,
    selection: (i32, i32),
    undo: VecDeque<EditTransaction>,
    redo: VecDeque<EditTransaction>,
    typing_group_active: bool,
    revision: u64,
    /// The latest edits of the text, oldest first.
    text_changes: VecDeque<TextChange>,
    /// Positions in the text from this revision on can be followed through `text_changes`.
    text_changes_since: u64,
    /// The revision when it was last opened or saved, to tell whether it changed since.
    saved_revision: u64,
    /// The addresses of the pictures on the web that it opened with. Only these come back when
    /// its text is moved about or translated.
    web_pictures: Vec<Arc<str>>,
    typed_marks: as_you_type::TypedMarks,
    /// The change that typing made last.
    automatic: Option<as_you_type::Automatic>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockKind {
    Bullet,
    Number,
    Quote,
}

impl RichComposeDocument {
    pub fn reset(&mut self) {
        let revision = self.revision.wrapping_add(1);
        *self = Self::default();
        self.revision = revision;
        self.text_changes_since = revision;
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text and its formatting as they are now, without what undoing takes, for work off
    /// the window's thread.
    pub(crate) fn contents(&self) -> Self {
        Self {
            text: self.text.clone(),
            styles: self.styles.clone(),
            empty_paragraph: self.empty_paragraph,
            typing_style: self.typing_style.clone(),
            typing_override: self.typing_override,
            base: self.base.clone(),
            selection: self.selection,
            revision: self.revision,
            text_changes_since: self.revision,
            ..Self::default()
        }
    }

    /// Whether the text and its formatting are `other`'s, with the same pictures and layout
    /// blocks in it.
    pub(crate) fn is_as(&self, other: &Self) -> bool {
        // An empty last line has its direction and alignment without a style.
        let last = |document: &Self| document.paragraph_style(document.text.len());
        self.text == other.text && self.styles == other.styles && last(self) == last(other)
    }

    /// The same text with `html` as the HTML of each layout block, or `None` when it has none.
    pub(crate) fn with_layouts(
        &self,
        mut html: impl FnMut(&LayoutBlock) -> Arc<str>,
    ) -> Option<Self> {
        self.layouts().next()?;
        let mut document = self.contents();
        for run in &mut document.styles {
            if let Some(block) = run.style.layout() {
                run.style.embed = Some(Embed::Layout(Arc::new(LayoutBlock {
                    id: block.id,
                    html: html(block),
                })));
            }
        }
        Some(document)
    }

    /// Forgets the edits so far, for text the message starts with, which undo
    /// never takes away.
    pub(crate) fn forget_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.typing_group_active = false;
    }

    /// Takes the text and formatting as they are for what was last opened or saved.
    pub(crate) fn mark_saved(&mut self) {
        self.saved_revision = self.revision;
    }

    /// Whether the text or its formatting changed since it was last opened or saved.
    pub(crate) fn changed_since_saved(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// Opens a signature's HTML to write, the composer's own as it was and other HTML with
    /// the formatting pasting keeps, with nothing to undo.
    pub(crate) fn load_signature_html(&mut self, html: &str) -> ComposeSelection {
        let selection = match signature_runs(html, &self.base) {
            Some((text, styles)) => self.reopen(text, styles, None),
            None => self.load("", 0, 0),
        };
        self.mark_saved();
        selection
    }

    /// Sets the default text style's font and size. What's typed into an empty message starts
    /// in it.
    pub(crate) fn set_base_style(&mut self, family: FontFamily, size: TextSize) {
        self.base = CharacterStyle {
            family,
            size,
            ..CharacterStyle::default()
        };
        if self.text.is_empty() {
            self.typing_style = CharacterStyle {
                paragraph: self.empty_paragraph.unwrap_or_default(),
                ..self.base.clone()
            };
        }
    }

    pub fn selection(&self) -> ComposeSelection {
        ComposeSelection {
            start: self.selection.0,
            end: self.selection.1,
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Where `range`, in the text as it was at `revision`, is now.
    pub(crate) fn follow(&self, revision: u64, range: Range<usize>) -> Followed {
        if revision < self.text_changes_since || revision > self.revision {
            return Followed::Lost;
        }
        let mut range = range;
        let mut bordered = false;
        for change in self.text_changes.iter().filter(|c| c.revision > revision) {
            if range.end < change.start {
                continue;
            }
            if range.end == change.start {
                bordered = true;
                continue;
            }
            if range.start < change.old_end {
                return Followed::Lost;
            }
            bordered |= range.start == change.old_end;
            let shift = |offset: usize| offset - change.old_end + change.new_end;
            range = shift(range.start)..shift(range.end);
        }
        if bordered {
            Followed::Bordered(range)
        } else {
            Followed::Kept(range)
        }
    }

    fn record_text_change(&mut self, start: usize, old_end: usize, new_end: usize) {
        if self.text_changes.len() == MAX_TEXT_CHANGES
            && let Some(oldest) = self.text_changes.pop_front()
        {
            self.text_changes_since = oldest.revision;
        }
        self.text_changes.push_back(TextChange {
            revision: self.revision,
            start,
            old_end,
            new_end,
        });
    }

    pub(crate) fn style_runs(&self) -> &[ComposeStyleRun] {
        &self.styles
    }

    pub(crate) fn typing_style(&self) -> &CharacterStyle {
        &self.typing_style
    }

    #[allow(dead_code)]
    pub(crate) fn memory_usage(&self) -> ComposeMemoryUsage {
        let mut usage = ComposeMemoryUsage {
            text_capacity: self.text.capacity(),
            style_run_bytes: self.styles.capacity() * std::mem::size_of::<ComposeStyleRun>(),
            undo_bytes: self.undo.capacity() * std::mem::size_of::<EditTransaction>(),
            redo_bytes: self.redo.capacity() * std::mem::size_of::<EditTransaction>(),
            ..Default::default()
        };
        let mut seen_text = HashSet::new();
        let mut seen_links = HashSet::new();
        count_style_links(&self.typing_style, &mut seen_links, &mut usage.link_bytes);
        for run in &self.styles {
            count_style_links(&run.style, &mut seen_links, &mut usage.link_bytes);
        }
        for (transactions, bytes) in [
            (&self.undo, &mut usage.undo_bytes),
            (&self.redo, &mut usage.redo_bytes),
        ] {
            for transaction in transactions {
                for style in [
                    &transaction.before_typing_style,
                    &transaction.after_typing_style,
                ] {
                    count_style_links(style, &mut seen_links, &mut usage.link_bytes);
                }
                for fragment in [&transaction.before, &transaction.after] {
                    *bytes += fragment.styles.capacity() * std::mem::size_of::<ComposeStyleRun>();
                    if seen_text.insert(Arc::as_ptr(&fragment.text) as *const u8 as usize) {
                        *bytes += fragment_text_bytes(&fragment.text);
                    }
                    for run in &fragment.styles {
                        count_style_links(&run.style, &mut seen_links, &mut usage.link_bytes);
                    }
                }
            }
        }
        usage.total_bytes = std::mem::size_of::<Self>()
            + usage.text_capacity
            + usage.style_run_bytes
            + usage.link_bytes
            + usage.undo_bytes
            + usage.redo_bytes;
        usage
    }

    /// Set the text a message starts with: a reply's quote, a reopened draft,
    /// a mail link's body. Undo stops here instead of removing it.
    pub fn load(&mut self, text: &str, anchor: i32, cursor: i32) -> ComposeSelection {
        let selection = self.synchronize(text, anchor, cursor);
        self.undo.clear();
        self.redo.clear();
        self.typing_group_active = false;
        selection
    }

    pub fn synchronize(&mut self, new_text: &str, anchor: i32, cursor: i32) -> ComposeSelection {
        self.synchronize_key_edit(new_text, anchor, cursor, "")
    }

    /// `key_text` must come from the immediately preceding ordinary key event.
    /// Callers pass an empty string for paste, IME, and unclassified edits.
    /// The line breaks of `new_text` become LF, which moves `anchor` and `cursor`
    /// after them: the returned selection is where they are in the text.
    pub fn synchronize_key_edit(
        &mut self,
        new_text: &str,
        anchor: i32,
        cursor: i32,
        key_text: &str,
    ) -> ComposeSelection {
        // Text pasted from Windows ends its lines with CRLF, and text from elsewhere can have
        // other line breaks.
        let mut positions = [
            valid_offset(new_text, anchor),
            valid_offset(new_text, cursor),
        ];
        let normalized = with_lf_line_breaks_at(new_text, &mut positions);
        let new_text: &str = &normalized;
        let (anchor, cursor) = (to_i32(positions[0]), to_i32(positions[1]));
        let continuation = continue_list_edit(&self.text, new_text, valid_offset(new_text, cursor));
        let continued = continuation.is_some();
        let (effective_text, anchor, cursor) = match continuation {
            Some((text, position)) => (Cow::Owned(text), position, position),
            None => (Cow::Borrowed(new_text), anchor, cursor),
        };

        if effective_text.as_ref() != self.text {
            let (start, old_end, new_end) = text_change_ranges(&self.text, &effective_text, cursor);
            let replaced = start..old_end;
            let inserted_len = new_end - start;
            let inserted = ComposeStyleRun {
                range: 0..inserted_len,
                style: if inserted_len > 0 {
                    CharacterStyle {
                        paragraph: self.paragraph_style(start),
                        ..self.typing_style.clone()
                    }
                } else {
                    CharacterStyle::default()
                },
            };
            let styles = replaced_style_runs(
                &self.styles,
                start,
                old_end,
                std::slice::from_ref(&inserted),
            );
            let before = self.take_snapshot();
            let marker_len = effective_text.len().saturating_sub(new_text.len());
            self.styles = styles;
            self.text = effective_text.into_owned();
            if marker_len > 0 {
                // The marker of a list item that Enter continues, which readers show in their
                // usual text, as markers the toolbar adds come in.
                let marker_end = valid_offset(&self.text, cursor);
                self.edit_styles(marker_end - marker_len, marker_end, |style| {
                    *style = CharacterStyle {
                        paragraph: style.paragraph,
                        ..CharacterStyle::default()
                    };
                });
            }
            // A line end typed on its own is Enter, also from an on-screen keyboard that
            // types it without a key event, as Android's can.
            if (key_text.is_empty() || key_text == "\n")
                && (if continued {
                    self.text[start..new_end].starts_with('\n')
                } else {
                    &self.text[start..new_end] == "\n"
                })
            {
                // Enter at the end of a heading goes on in body text.
                let next = start + 1;
                let next_line = self.line_at(next);
                if line_prefix_len(next_line) == next_line.len()
                    && next + next_line.len() < self.text.len()
                {
                    let end = next + next_line.len() + 1;
                    self.edit_styles(next, end, |style| style.heading = 0);
                }
                self.typing_style.heading = self.paragraph_heading(next);
            }
            let (mut anchor, mut cursor) = (anchor, cursor);
            let (mut start, mut new_end) = (start, new_end);
            if continued {
                // An item Enter adds or moves out within a list shifts the numbers below it,
                // and in a list joined from two, those above it too, which moves the edit.
                let caret = valid_offset(&self.text, cursor);
                let renumbering = list_renumbering(&self.text, caret..caret);
                let mut offsets = [valid_offset(&self.text, anchor), caret, start, new_end];
                splice_plain(&mut self.text, &mut self.styles, &renumbering, &mut offsets);
                (anchor, cursor) = (to_i32(offsets[0]), to_i32(offsets[1]));
                (start, new_end) = (offsets[2], offsets[3]);
            }
            self.auto_link_urls();
            self.normalize_paragraphs(start..new_end, Some((&before, replaced)));
            self.bump_revision();
            let selection = self.update_selection_internal(anchor, cursor, false);
            self.commit_edit_with_key(before, key_text);
            return selection;
        }
        self.update_selection(anchor, cursor)
    }

    pub fn update_selection(&mut self, anchor: i32, cursor: i32) -> ComposeSelection {
        self.update_selection_internal(anchor, cursor, true)
    }

    fn update_selection_internal(
        &mut self,
        anchor: i32,
        cursor: i32,
        break_typing_group: bool,
    ) -> ComposeSelection {
        let anchor = valid_offset(&self.text, anchor);
        let cursor = valid_offset(&self.text, cursor);
        if break_typing_group && self.selection != (to_i32(anchor), to_i32(cursor)) {
            self.typing_group_active = false;
        }
        self.selection = (to_i32(anchor), to_i32(cursor));
        self.keep_automatic_at(self.selection);

        if anchor == cursor && self.typing_override != Some(cursor) {
            self.typing_style = self.typing_style_at(cursor);
            self.typing_override = None;
        } else if anchor != cursor {
            self.typing_style.paragraph = self.paragraph_style(anchor.min(cursor));
            self.typing_override = None;
        }

        ComposeSelection {
            start: to_i32(anchor),
            end: to_i32(cursor),
        }
    }

    /// The style of what's typed at `cursor`: that of the text before it, or at the start of a
    /// line, list item or quote, of the text after it, past the marker. An empty last line
    /// inherits the preceding inline style without its link, and has its own paragraph style.
    fn typing_style_at(&self, cursor: usize) -> CharacterStyle {
        let mut style = self.typing_style_near(cursor);
        // Only typing inside the span should extend it.
        if style.inline_direction.is_some()
            && self.style_at(cursor).and_then(|next| next.inline_direction)
                != style.inline_direction
        {
            style.inline_direction = None;
        }
        // What's typed next to an image or a layout block is text.
        CharacterStyle {
            embed: None,
            paragraph: self.paragraph_style(cursor),
            ..style
        }
    }

    /// The style of the text around `cursor`, which typing there follows.
    fn typing_style_near(&self, cursor: usize) -> CharacterStyle {
        let line_start = paragraph::start(&self.text, cursor);
        let content_start = line_start + line_prefix_len(self.line_at(line_start));
        if cursor > content_start {
            return self
                .style_at(cursor - 1)
                .cloned()
                .unwrap_or_else(|| self.base.clone());
        }
        if let Some(style) = self.style_at(content_start) {
            return style.clone();
        }
        line_start
            .checked_sub(1)
            .and_then(|line_end_above| self.style_at(line_end_above))
            .map_or_else(
                || self.base.clone(),
                // A new line after the last starts as body text, also below a heading.
                |style| CharacterStyle {
                    link: None,
                    link_is_auto: false,
                    heading: 0,
                    ..style.clone()
                },
            )
    }

    /// Backspace, or Delete unless `backward`. Keep the original caret and the
    /// removed styles in the same undo step. Backspace right after a change that
    /// typing made takes that back instead.
    pub(crate) fn delete_beside_caret(&mut self, backward: bool) -> ComposeSelection {
        if backward && let Some(selection) = self.take_back_automatic() {
            return selection;
        }
        let (start, end) = ordered(
            valid_offset(&self.text, self.selection.0),
            valid_offset(&self.text, self.selection.1),
        );
        let range = paragraph::deletion(&self.text, start..end, backward);
        if range.is_empty() {
            return self.selection();
        }
        let caret = range.start;
        self.replace_runs(range, "", &[], None, caret)
    }

    pub fn insert_text(&mut self, value: &str) -> ComposeSelection {
        let normalized = with_lf_line_breaks(value);
        let value: &str = &normalized;
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let (start, end) = ordered(anchor, cursor);
        if value.is_empty() && start == end {
            return self.update_selection(to_i32(start), to_i32(end));
        }

        let style = self.typing_style.clone();
        let inserted = ComposeStyleRun {
            range: 0..value.len(),
            style,
        };
        let styles = replaced_style_runs(&self.styles, start, end, std::slice::from_ref(&inserted));
        let mut text = String::with_capacity(self.text.len() - (end - start) + value.len());
        text.push_str(&self.text[..start]);
        text.push_str(value);
        text.push_str(&self.text[end..]);
        let before = self.take_snapshot();
        self.typing_override = None;
        self.styles = styles;
        self.text = text;
        self.auto_link_urls();
        self.normalize_paragraphs(start..start + value.len(), Some((&before, start..end)));
        self.bump_revision();
        let caret = start.saturating_add(value.len());
        let selection = self.update_selection(to_i32(caret), to_i32(caret));
        self.commit_edit(before);
        selection
    }

    /// Puts `revised` in place of the text in `range` as one undoable edit that changes only
    /// the words that differ (#241): words that stay keep their formatting, new words take that
    /// of the words they replace, or else of the text before them, and pictures stay where they
    /// are. Selects the revised text when `select`, else puts the caret after it. `None` when
    /// `revised` is the text as it is.
    pub(crate) fn revise(
        &mut self,
        range: Range<usize>,
        revised: &str,
        select: bool,
    ) -> Option<ComposeSelection> {
        let normalized = with_lf_line_breaks(revised);
        let revised: &str = &normalized;
        let range = valid_offset(&self.text, to_i32(range.start))
            ..valid_offset(&self.text, to_i32(range.end));
        let mut pieces: Vec<(Range<usize>, String)> = Vec::new();
        for edit in crate::word_diff::word_edits(&self.text[range.clone()], revised) {
            // A revision can't make pictures or layout blocks, and keeps those the text has.
            let mut inserted: String = revised[edit.new]
                .chars()
                .filter(|character| *character != OBJECT_PLACEHOLDER)
                .collect();
            let (start, end) = (range.start + edit.old.start, range.start + edit.old.end);
            let mut at = start;
            for (offset, _) in self.text[start..end].match_indices(OBJECT_PLACEHOLDER) {
                // A picture keeps the line breaks around it too.
                let picture = start + offset;
                let mut kept = picture;
                if kept > at && self.text[..kept].ends_with('\n') {
                    kept -= 1;
                }
                pieces.push((at..kept, std::mem::take(&mut inserted)));
                at = picture + OBJECT_PLACEHOLDER.len_utf8();
                if at < end && self.text[at..].starts_with('\n') {
                    at += 1;
                }
            }
            pieces.push((at..end, inserted));
        }
        pieces.retain(|(range, text)| !range.is_empty() || !text.is_empty());
        if pieces.is_empty() {
            return None;
        }
        Some(self.replace_pieces(range, pieces, select))
    }

    /// Puts the text of each of `pieces`, which stand in `range` in order, in its place, as one
    /// undoable edit, as [`Self::revise`] says.
    fn replace_pieces(
        &mut self,
        range: Range<usize>,
        pieces: Vec<(Range<usize>, String)>,
        select: bool,
    ) -> ComposeSelection {
        // From start to end in one go, as thousands of places can change at once.
        let mut text = String::with_capacity(self.text.len());
        let mut styles = Vec::with_capacity(self.styles.len());
        let keep = |text: &mut String, styles: &mut Vec<_>, kept: Range<usize>| {
            let at = text.len();
            text.push_str(&self.text[kept.clone()]);
            let first = self
                .styles
                .partition_point(|run| run.range.end <= kept.start);
            for run in &self.styles[first..] {
                if run.range.start >= kept.end {
                    break;
                }
                let start = at + run.range.start.max(kept.start) - kept.start;
                let end = at + run.range.end.min(kept.end) - kept.start;
                push_style_run(styles, start..end, run.style.clone());
            }
        };
        let mut from = 0;
        for (piece, inserted) in pieces {
            keep(&mut text, &mut styles, from..piece.start);
            from = piece.end;
            let at = text.len();
            text.push_str(&inserted);
            push_style_run(&mut styles, at..text.len(), self.revised_style(piece));
        }
        let end = text.len() + range.end - from;
        keep(&mut text, &mut styles, from..self.text.len());
        let before = self.take_snapshot();
        self.typing_override = None;
        self.styles = styles;
        self.text = text;
        self.auto_link_urls();
        // Every paragraph of a revision is one the message had, unless none are left.
        let replaced = (range.start == end).then(|| (&before, range.clone()));
        self.normalize_paragraphs(range.start..end, replaced);
        self.bump_revision();
        let anchor = if select { range.start } else { end };
        let selection = self.update_selection(to_i32(anchor), to_i32(end));
        self.commit_edit(before);
        selection
    }

    /// The style of text that takes the place of `range` in a revision: that of the text it
    /// replaces, or for new text, that of the text before it, outside any link that doesn't
    /// go on after it.
    fn revised_style(&self, range: Range<usize>) -> CharacterStyle {
        if !range.is_empty()
            && let Some(style) = self.style_at(range.start)
            && style.embed.is_none()
        {
            return style.clone();
        }
        let mut style = self.typing_style_at(range.start);
        if style.link.is_some()
            && self
                .style_at(range.end)
                .and_then(|after| after.link.as_ref())
                != style.link.as_ref()
        {
            style.link = None;
            style.link_is_auto = false;
        }
        style
    }

    /// Replaces `range` with `text` as one undoable edit and puts the caret
    /// at `caret`. The text comes in unformatted: what moves into the message
    /// from outside it, such as a quote, takes no formatting from the caret.
    pub fn replace_unformatted(
        &mut self,
        range: Range<usize>,
        text: &str,
        caret: usize,
    ) -> ComposeSelection {
        self.replace_styled(range, text, CharacterStyle::default(), caret)
    }

    /// Pastes HTML from the clipboard over the selection, as one undoable edit with the caret
    /// after it: text copied from a message being written as it was, and HTML from elsewhere
    /// with the formatting `compose_paste` keeps, or as a layout block where `layout` keeps a
    /// layout the text's lines can't hold. `None` when it holds no text, for the plain text to
    /// go in instead.
    pub(crate) fn paste_html(
        &mut self,
        html: &str,
        layout: PastedLayout,
    ) -> Option<ComposeSelection> {
        let kept = || {
            crate::compose_paste::layout_html(html)
                .and_then(|layout| LayoutBlock::new(&layout))
                .map(layout_runs)
        };
        let (mut text, mut runs, empty_paragraph) = if html.contains(COPIED_MARK) {
            let mut body = import_body_html(html)?;
            body.leave_out_web_pictures(&|src| self.web_pictures.iter().any(|own| **own == *src));
            (body.text, body.styles, body.empty_paragraph)
        } else {
            let (text, runs) = (layout == PastedLayout::Keep)
                .then(kept)
                .flatten()
                .or_else(|| crate::compose_paste::styled_text(html, &self.base))
                .filter(|(text, _)| !text.trim().is_empty())?;
            (text, runs, None)
        };
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let (start, end) = ordered(anchor, cursor);
        // A list or quote marker belongs at the start of a line.
        let line_start = paragraph::start(&self.text, start);
        if start != line_start
            && let Some((_, marker)) = block_prefix_text(&text)
        {
            text.drain(..marker);
            runs.retain_mut(|run| {
                run.range =
                    run.range.start.saturating_sub(marker)..run.range.end.saturating_sub(marker);
                !run.range.is_empty()
            });
        }
        if text.is_empty() {
            return None;
        }
        // Words without a line of their own take the format of the one they go into, as what is
        // typed there does, but for what they bring themselves.
        if !text.contains('\n') && line_prefix_len(&text) == 0 {
            let paragraph = self.paragraph_style(start);
            let heading = self.active_marks().heading;
            for run in &mut runs {
                run.style.paragraph = run.style.paragraph.or(paragraph);
                if run.style.heading == 0 {
                    run.style.heading = heading;
                }
            }
        }
        let caret = start + text.len();
        Some(self.replace_runs(start..end, &text, &runs, empty_paragraph, caret))
    }

    /// Swaps the signature block `old`, which the text holds once, for the signature `html`
    /// under a `-- ` line, in its formatting or as `plain` text, or puts that block at `at` when
    /// there's no old one, as one undoable edit that leaves the caret where it was. Without the
    /// `separator`, or when the signature has a `-- ` line of its own, it goes in after a blank
    /// line. Returns the block it put in, which marks the signature for the next swap, or `None`
    /// when `html` holds no text.
    pub(crate) fn replace_signature(
        &mut self,
        old: Option<&str>,
        at: usize,
        html: Option<&str>,
        plain: bool,
        separator: bool,
    ) -> (ComposeSelection, Option<String>) {
        let range = match old.and_then(|old| {
            crate::account_mail_preferences::managed_signature(&self.text, old)
                .or_else(|| self.text.find(old))
                .map(|start| start..start + old.len())
        }) {
            Some(range) => range,
            None => {
                let at = valid_offset(&self.text, to_i32(at));
                at..at
            }
        };
        let signature =
            html.and_then(|html| signature_runs(html, &self.base))
                .map(|(text, runs)| {
                    // A signature takes the message's font and size where it names none, as mail
                    // apps' signatures match the default message font.
                    let runs = runs
                        .into_iter()
                        .map(|mut run| {
                            if run.style.family == FontFamily::Default {
                                run.style.family = self.base.family.clone();
                            }
                            if run.style.size == TextSize::Normal {
                                run.style.size = self.base.size;
                            }
                            run
                        })
                        .collect::<Vec<_>>();
                    if !plain {
                        return (text, runs);
                    }
                    // In plain text, as plain text writes links and pictures.
                    let (text, _) = plain_text_of(&text, &runs, false, 0);
                    let run = ComposeStyleRun {
                        range: 0..text.len(),
                        style: self.base.clone(),
                    };
                    (text, vec![run])
                });
        let mut block = String::new();
        let mut runs = Vec::new();
        if let Some((text, signature_runs)) = signature {
            // One written for apps that leave the line out may have its own, which is enough.
            let opening = if separator
                && !has_separator_line(&objects_as_text(&text, &signature_runs, false))
            {
                SIGNATURE_SEPARATOR
            } else {
                SIGNATURE_GAP
            };
            block.push_str(opening);
            runs.push(ComposeStyleRun {
                range: 0..opening.len(),
                style: self.base.clone(),
            });
            let shift = block.len();
            block.push_str(&text);
            runs.extend(signature_runs.into_iter().map(|run| ComposeStyleRun {
                range: run.range.start + shift..run.range.end + shift,
                style: run.style,
            }));
        }
        if range.is_empty() && block.is_empty() {
            return (self.selection(), None);
        }
        // Its line breaks become LF here, not only in the text, as the next swap finds the
        // signature by the block.
        if let Some((text, styled)) = with_lf_line_breaks_styled(&block, &runs, &mut []) {
            (block, runs) = (text, styled);
        }
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let follow = |offset: usize| {
            if offset <= range.start {
                offset
            } else if offset >= range.end {
                offset - range.len() + block.len()
            } else {
                range.start
            }
        };
        let (anchor, cursor) = (follow(anchor), follow(cursor));
        let selection = self.replace_runs(range, &block, &runs, None, cursor);
        let selection = if anchor == cursor {
            selection
        } else {
            self.update_selection(to_i32(anchor), to_i32(cursor))
        };
        (selection, (!block.is_empty()).then_some(block))
    }

    /// The block of the signature `html` that the text before `end` ends with, as the composer
    /// put it in: with the same words, links and pictures, under its `-- ` line or without one.
    /// It also counts without its pictures, which a draft can come back without, and as the text
    /// the signature turns into in plain text.
    pub(crate) fn signature_before(&self, end: usize, html: &str) -> Option<Range<usize>> {
        let empty = || Self {
            base: self.base.clone(),
            ..Self::default()
        };
        let mut formatted = empty();
        formatted
            .replace_signature(None, 0, Some(html), false, false)
            .1?;
        let texts = [false, true]
            .map(|described| formatted.plain_text_range(0..formatted.text.len(), described));
        let mut forms = vec![formatted];
        if html.contains("<img") {
            let bare = crate::compose_paste::with_picture_sources(html, |_| Some(String::new()));
            let mut form = empty();
            let block = form.replace_signature(None, 0, Some(&bare), false, false).1;
            if block.is_some() && !form.plain_text().trim().is_empty() {
                forms.push(form);
            }
        }
        for text in texts {
            let mut form = empty();
            form.load(&text, 0, 0);
            forms.push(form);
        }
        let end = self.text.get(..end)?.trim_end().len();
        // Versions differ in how they part the text of a table's cells.
        let by_words = html.contains("<table");
        forms
            .iter()
            .filter_map(|form| {
                let start = self.reads_as_before(end, form, by_words)?;
                self.signature_opening(start, has_separator_line(&form.text))
            })
            .min()
            .map(|start| start..end)
    }

    /// Where the text before `end` starts to read as the whole of `other`: the same words with
    /// the same links, pictures and layout blocks, however they are formatted. The spaces that
    /// end a line don't count, as mail on its way loses them, nor what kind a space is, and
    /// `by_words` no other white space either.
    fn reads_as_before(&self, end: usize, other: &Self, by_words: bool) -> Option<usize> {
        let blank = |character: char| (by_words || character != '\n') && character.is_whitespace();
        let read = other.text.trim();
        let before = other.text.len() - other.text.trim_start().len();
        let mut own = self.text[..end].char_indices().rev().peekable();
        let mut others = read.char_indices().rev().peekable();
        let (mut start, mut line_end) = (end, true);
        loop {
            if line_end {
                while own.next_if(|(_, character)| blank(*character)).is_some() {}
                while others.next_if(|(_, character)| blank(*character)).is_some() {}
            }
            let Some((other_at, expected)) = others.next() else {
                return Some(start);
            };
            let (at, character) = own.next()?;
            let same = if blank(expected) {
                blank(character)
            } else {
                character == expected
                    && same_content(self.style_at(at), other.style_at(before + other_at))
            };
            if !same {
                return None;
            }
            start = at;
            line_end = expected == '\n' || by_words && blank(expected);
        }
    }

    /// Where the block of the signature whose text starts at `start` does: at its `-- ` line,
    /// unless it `has_line` of its own, and at the blank line above. `None` when it isn't set
    /// off from the text above it, as only a signature the composer put in is.
    fn signature_opening(&self, start: usize, has_line: bool) -> Option<usize> {
        // The first cells of its table can be empty, and its first rows.
        let above = self.text[..start].trim_end_matches([' ', '\t']);
        if !above.is_empty() && !above.ends_with('\n') {
            return None;
        }
        let line = above
            .strip_suffix('\n')
            .map(|above| above.trim_end().rfind('\n').map_or(0, |at| at + 1))
            .filter(|line| !has_line && above[*line..].trim_end() == "--");
        let above = &above[..line.unwrap_or(above.len())];
        let written = above.trim_end().len();
        let mut breaks = above[written..]
            .rmatch_indices('\n')
            .map(|(at, _)| written + at);
        let (last, blank) = (breaks.next(), breaks.next());
        if line.is_none() && written > 0 && blank.is_none() {
            return None;
        }
        Some(blank.or(last).unwrap_or(above.len()))
    }

    /// Puts `image` in place of the selection, as one undoable edit with the caret after it,
    /// in the paragraph's alignment and any link the text there has.
    pub(crate) fn insert_image(&mut self, image: InlineImage) -> ComposeSelection {
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let (start, end) = ordered(anchor, cursor);
        let style = CharacterStyle {
            embed: Some(Embed::Image(Arc::new(image))),
            ..self.typing_style.clone()
        };
        let mut placeholder = [0; 4];
        let text = OBJECT_PLACEHOLDER.encode_utf8(&mut placeholder);
        let caret = start + text.len();
        self.replace_styled(start..end, text, style, caret)
    }

    /// The image the selection holds, when it holds that and nothing else, for its controls.
    pub(crate) fn selected_image(&self) -> Option<&Arc<InlineImage>> {
        self.selected_object()?.image()
    }

    /// The layout block the selection holds, when it holds that and nothing else, for its
    /// controls.
    pub(crate) fn selected_layout(&self) -> Option<&Arc<LayoutBlock>> {
        self.selected_object()?.layout()
    }

    /// The style of the object placeholder the selection holds, when it holds that alone.
    fn selected_object(&self) -> Option<&CharacterStyle> {
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let (start, end) = ordered(anchor, cursor);
        let mut selected = self.text[start..end].chars();
        if selected.next() != Some(OBJECT_PLACEHOLDER) || selected.next().is_some() {
            return None;
        }
        self.style_at(start)
    }

    /// Puts the layout block `html` lays out in place of the one the selection holds, as one
    /// undoable edit that leaves the new block selected. `None`, changing nothing, when the
    /// selection holds no layout block alone, or when nothing in `html` shows.
    pub(crate) fn replace_selected_layout(&mut self, html: &str) -> Option<ComposeSelection> {
        self.selected_layout()?;
        // One of a draft keeps the pictures on the web that it had.
        let block = if html.contains("<img") && self.selected_layout()?.html.contains("src=\"http")
        {
            LayoutBlock::of_draft(html)?
        } else {
            LayoutBlock::new(html)?
        };
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let (start, end) = ordered(anchor, cursor);
        let (text, mut runs) = layout_runs(block);
        // It lines up as the block it replaces did.
        let paragraph = self.paragraph_style(start);
        for run in &mut runs {
            run.style.paragraph = paragraph;
        }
        let caret = start + text.len();
        self.replace_runs(start..end, &text, &runs, None, caret);
        Some(self.update_selection(to_i32(start), to_i32(caret)))
    }

    /// Takes the layout block the selection holds apart into text in the message's formatting,
    /// as one undoable edit with the caret after it. `None` when the selection holds no layout
    /// block alone, or one with no text.
    fn edit_layout_as_text(&mut self, start: usize, end: usize) -> Option<ComposeSelection> {
        let block = Arc::clone(self.selected_layout()?);
        let (text, runs) = block.styled_text(&self.base)?;
        let caret = start + text.len();
        Some(self.replace_runs(start..end, &text, &runs, None, caret))
    }

    /// The images in the text, in order.
    pub(crate) fn images(&self) -> impl Iterator<Item = &Arc<InlineImage>> {
        self.styles.iter().filter_map(|run| run.style.image())
    }

    /// The layout blocks in the text, in order.
    pub(crate) fn layouts(&self) -> impl Iterator<Item = &Arc<LayoutBlock>> {
        self.styles.iter().filter_map(|run| run.style.layout())
    }

    /// The text as mail read as plain text gets it: each link followed by its address where its
    /// text doesn't show it, and each picture named in its place.
    pub(crate) fn plain_text(&self) -> String {
        plain_text_of(&self.text, &self.styles, true, 0).0
    }

    /// The text in `range` as [`Self::make_plain`] writes it.
    pub(crate) fn plain_text_in(&self, range: Range<usize>) -> String {
        self.plain_text_range(range, false)
    }

    /// [`Self::plain_text`] of the text before offset `at` and of the rest, for something to go
    /// in between, as the block of files shared by link goes in above the signature.
    pub(crate) fn plain_text_around(&self, at: usize) -> (String, String) {
        (
            self.plain_text_range(0..at, true),
            self.plain_text_range(at..self.text.len(), true),
        )
    }

    /// The text in `range` as plain text, each picture as its description, or as its alt text
    /// alone when `described` is false.
    fn plain_text_range(&self, range: Range<usize>, described: bool) -> String {
        let range = valid_offset(&self.text, to_i32(range.start))
            ..valid_offset(&self.text, to_i32(range.end));
        let runs = self
            .styles
            .iter()
            .filter_map(|run| {
                let start = run.range.start.max(range.start);
                let end = run.range.end.min(range.end);
                (start < end).then(|| ComposeStyleRun {
                    range: start - range.start..end - range.start,
                    style: run.style.clone(),
                })
            })
            .collect::<Vec<_>>();
        plain_text_of(&self.text[range], &runs, described, 0).0
    }

    /// Whether the text has formatting that [`Self::make_plain`] takes out.
    pub(crate) fn has_formatting(&self) -> bool {
        self.text
            .split('\n')
            .any(|line| line.starts_with(QUOTE_MARKER))
            || self
                .empty_paragraph
                .is_some_and(|style| style != ParagraphStyle::default())
            || self
                .styles
                .iter()
                .any(|run| !is_plain_style(&run.style, &self.base))
    }

    /// Takes all formatting out of the text, as one undoable edit that keeps the caret in its
    /// place: links keep their addresses after their text, and pictures leave their alt text.
    /// `None` when the text has no formatting to take out.
    pub(crate) fn make_plain(&mut self) -> Option<ComposeSelection> {
        if !self.has_formatting() {
            return None;
        }
        let caret = valid_offset(&self.text, self.selection.1);
        let (text, caret) = plain_text_of(&self.text, &self.styles, false, caret);
        // Quote blocks become the quote marks plain text writes them with.
        let (text, caret) = with_plain_text_quotes_at(&text, caret);
        let end = self.text.len();
        Some(self.replace_styled(0..end, &text, self.base.clone(), caret))
    }

    /// The text as plain text shows it, each image as its description and each layout block
    /// as its text.
    pub(crate) fn text_with_image_descriptions(&self) -> String {
        objects_as_text(&self.text, &self.styles, true)
    }

    /// The selection as HTML and as plain text, for the clipboard: the HTML pastes back into a
    /// message as it was, and other apps read either.
    pub fn selection_html(&self) -> Option<(String, String)> {
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let (start, end) = ordered(anchor, cursor);
        if start == end {
            return None;
        }
        let part = RichComposeDocument {
            text: self.text[start..end].to_owned(),
            empty_paragraph: (end == self.text.len())
                .then_some(self.empty_paragraph)
                .flatten(),
            styles: self
                .styles
                .iter()
                .filter(|run| run.range.start < end && run.range.end > start)
                .map(|run| ComposeStyleRun {
                    range: run.range.start.max(start) - start..run.range.end.min(end) - start,
                    style: run.style.clone(),
                })
                .collect(),
            ..Self::default()
        };
        // As in web engines, words from one line are only words, and not a line of their own,
        // unless they are all of a line with a format of its own.
        let line_start = paragraph::start(&self.text, start);
        let starts_line = start <= line_start + line_prefix_len(&self.text[line_start..]);
        let ends_line = end == self.text.len() || self.text[end..].starts_with('\n');
        let in_heading = part.paragraph_heading(0) > 0;
        let has_format = part.paragraph_style(0) != ParagraphStyle::default() || in_heading;
        let is_words = !part.text.contains('\n')
            && !part.text.trim().is_empty()
            && line_prefix_len(&part.text) == 0
            && !(starts_line && ends_line && has_format);
        let html = if is_words {
            let mut html = String::new();
            let all = 0..part.text.len();
            append_inline_html(&mut html, &part.text, &part.styles, all, in_heading);
            html
        } else {
            part.body_html()?
        };
        // Other apps read pictures as their alt text, and layout blocks as their text.
        let text = objects_as_text(&part.text, &part.styles, false);
        Some((
            format!("{COPIED_MARK}{html}"),
            with_plain_text_quotes(&text),
        ))
    }

    /// Replaces the word at `range` with `text` in the word's formatting, as one undoable
    /// edit, with the caret after it: a spelling correction.
    pub fn replace_word(&mut self, range: Range<usize>, text: &str) -> ComposeSelection {
        let style = self.style_at(range.start).cloned().unwrap_or_default();
        let caret = range.start + text.len();
        self.replace_styled(range, text, style, caret)
    }

    fn replace_styled(
        &mut self,
        range: Range<usize>,
        text: &str,
        style: CharacterStyle,
        caret: usize,
    ) -> ComposeSelection {
        let inserted = ComposeStyleRun {
            range: 0..text.len(),
            style,
        };
        self.replace_runs(range, text, std::slice::from_ref(&inserted), None, caret)
    }

    /// Replaces `range` with `text` in the styles of `runs`, which cover it, as one undoable
    /// edit, and puts the caret at `caret`. Line breaks in `text` become LF, which moves a
    /// caret after them.
    fn replace_runs(
        &mut self,
        range: Range<usize>,
        text: &str,
        runs: &[ComposeStyleRun],
        empty_paragraph: Option<ParagraphStyle>,
        caret: usize,
    ) -> ComposeSelection {
        let mut moved = [caret.saturating_sub(range.start)];
        let normalized = with_lf_line_breaks_styled(text, runs, &mut moved);
        let (text, runs) = normalized.as_ref().map_or((text, runs), |(text, runs)| {
            (text.as_str(), runs.as_slice())
        });
        let caret = if caret < range.start {
            caret
        } else {
            range.start + moved[0]
        };
        let styles = replaced_style_runs(&self.styles, range.start, range.end, runs);
        let mut replaced = String::with_capacity(self.text.len() - range.len() + text.len());
        replaced.push_str(&self.text[..range.start]);
        replaced.push_str(text);
        replaced.push_str(&self.text[range.end..]);
        let before = self.take_snapshot();
        self.typing_override = None;
        self.styles = styles;
        self.text = replaced;
        self.auto_link_urls();
        self.normalize_paragraphs(
            range.start..range.start + text.len(),
            Some((&before, range.clone())),
        );
        // A final empty paragraph has no style run. In the middle of the
        // document, the following text already owns that paragraph.
        if range.end == before.text.len() && empty_paragraph.is_some() {
            self.empty_paragraph = empty_paragraph;
        }
        self.bump_revision();
        let selection = self.update_selection(to_i32(caret), to_i32(caret));
        self.commit_edit(before);
        selection
    }

    pub fn format(
        &mut self,
        kind: &str,
        source: &str,
        anchor: i32,
        cursor: i32,
    ) -> ComposeSelection {
        self.typing_group_active = false;
        let selection = if source != self.text {
            self.synchronize(source, anchor, cursor)
        } else {
            self.update_selection(anchor, cursor)
        };

        let anchor = valid_offset(&self.text, selection.start);
        let cursor = valid_offset(&self.text, selection.end);
        let (start, end) = ordered(anchor, cursor);

        match kind.split_once(':') {
            Some(("color", value)) => {
                let color = parse_rgb(value);
                self.set_text_style(start, end, |style| style.color = color);
            }
            Some(("highlight", value)) => {
                let highlight = parse_rgb(value);
                self.set_text_style(start, end, |style| style.highlight = highlight);
            }
            Some(("size", value)) => {
                if let Some(size) = TextSize::from_name(value) {
                    self.set_text_style(start, end, |style| style.size = size);
                }
            }
            Some(("family", value)) => {
                if let Some(family) = FontFamily::from_name(value) {
                    self.set_text_style(start, end, |style| style.family = family.clone());
                }
            }
            Some(("align", value)) => {
                if let Some(align) = Alignment::from_name(value) {
                    self.format_paragraphs(start..end, |style| style.align = align);
                }
            }
            Some(("direction", value)) => {
                if let Some(direction) = ParagraphDirection::from_name(value) {
                    self.format_paragraphs(start..end, |style| style.direction = direction);
                }
            }
            Some(("heading", value)) => {
                if let Ok(level) = value.trim().parse::<u8>() {
                    self.set_heading(start, end, level);
                }
            }
            Some(("image-size", value)) => {
                if let Some(size) = ImageSize::from_name(value) {
                    self.edit_images(start, end, |image| {
                        if size.fits(image.width) {
                            image.shown_width = size.width();
                        }
                    });
                }
            }
            // A width from dragging the image's corner, in CSS pixels.
            Some(("image-width", value)) => {
                if let Ok(width) = value.trim().parse::<u32>() {
                    self.edit_images(start, end, |image| {
                        image.shown_width =
                            (width < image.width).then_some(width.max(MIN_IMAGE_WIDTH));
                    });
                }
            }
            Some(("image-alt", value)) => {
                let alt: Arc<str> = value
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into();
                self.edit_images(start, end, |image| image.alt = alt.clone());
            }
            _ => match kind {
                "bold" => self.toggle_mark(BOLD, start, end),
                "italic" => self.toggle_mark(ITALIC, start, end),
                "underline" => self.toggle_mark(UNDERLINE, start, end),
                "strike" => self.toggle_mark(STRIKE, start, end),
                "code" => self.toggle_mark(CODE, start, end),
                // Back to the default text style, as Remove formatting leaves text in other
                // composers: links and paragraph formatting stay.
                "clear" => {
                    let base = self.base.clone();
                    self.set_text_style(start, end, |style| {
                        *style = CharacterStyle {
                            link: style.link.clone(),
                            link_is_auto: style.link_is_auto,
                            inline_direction: style.inline_direction,
                            paragraph: style.paragraph,
                            embed: style.embed.clone(),
                            heading: style.heading,
                            ..base.clone()
                        };
                    });
                }
                // What the selection holds goes, as a selected image's Remove button asks.
                "delete" if start != end => return self.insert_text(""),
                // A selected layout block's Edit as text.
                "layout-text" => {
                    if let Some(selection) = self.edit_layout_as_text(start, end) {
                        return selection;
                    }
                }
                "bullet" => return self.toggle_block(BlockKind::Bullet, start, end),
                "number" => return self.toggle_block(BlockKind::Number, start, end),
                "quote" => return self.toggle_block(BlockKind::Quote, start, end),
                "indent" => return self.indent_lines(start, end, false),
                "rule" => return self.insert_rule(start, end),
                "outdent" => return self.indent_lines(start, end, true),
                _ => {}
            },
        }

        // The edit uses the ordered range. Keep the anchor and the moving
        // end in the order reported by the editor, including after a drag.
        self.selection()
    }

    /// Mark the edit just made, to follow it through undo and redo.
    pub fn mark_last_edit(&mut self) -> Option<EditMark> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // Typing that follows is an edit of its own.
        self.typing_group_active = false;
        let transaction = self.undo.back_mut()?;
        let mark = EditMark(NEXT.fetch_add(1, Ordering::Relaxed));
        transaction.mark = Some(mark);
        Some(mark)
    }

    pub fn edit_state(&self, mark: EditMark) -> EditState {
        let marked = |transaction: &EditTransaction| transaction.mark == Some(mark);
        if self.undo.iter().any(marked) {
            EditState::Applied
        } else if self.redo.iter().any(marked) {
            EditState::Undone
        } else {
            EditState::Gone
        }
    }

    pub fn history(&mut self, direction: &str) -> Option<ComposeSelection> {
        self.typing_group_active = false;
        if direction == "redo" {
            let mut transaction = self.redo.pop_back()?;
            transaction.before_typing_style = self.typing_style.clone();
            transaction.before_typing_override = self.typing_override;
            transaction.before_selection = self.selection;
            self.apply_transaction(&transaction, true);
            self.undo.push_back(transaction);
        } else {
            let mut transaction = self.undo.pop_back()?;
            transaction.after_typing_style = self.typing_style.clone();
            transaction.after_typing_override = self.typing_override;
            transaction.after_selection = self.selection;
            self.apply_transaction(&transaction, false);
            self.redo.push_back(transaction);
        }
        self.trim_history();
        Some(ComposeSelection {
            start: self.selection.0,
            end: self.selection.1,
        })
    }

    pub fn active_marks(&self) -> ActiveMarks {
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let (start, end) = ordered(anchor, cursor);
        let typing = std::slice::from_ref(&self.typing_style);
        let selected: Vec<&CharacterStyle> = if start == end {
            typing.iter().collect()
        } else {
            self.styles
                .iter()
                .filter(|run| run.range.start < end && run.range.end > start)
                .filter(|run| {
                    self.text[run.range.start.max(start)..run.range.end.min(end)]
                        .chars()
                        .any(|character| !character.is_whitespace())
                })
                .map(|run| &run.style)
                .collect()
        };
        let marks = selected
            .iter()
            .map(|style| style.marks)
            .reduce(|common, value| common & value)
            .unwrap_or_default();
        /// The value every selected character shares, if they share one.
        fn shared<T: PartialEq>(
            styles: &[&CharacterStyle],
            value: impl Fn(&CharacterStyle) -> T,
        ) -> Option<T> {
            let first = value(styles.first()?);
            styles
                .iter()
                .all(|style| value(style) == first)
                .then_some(first)
        }
        let paragraph = self.paragraph_style(start);
        let line_start = paragraph::start(&self.text, start);
        let auto_align = paragraph.align == Alignment::Auto;
        let nothing_to_follow = |at| {
            self.line_at(at).is_empty()
                && self.paragraph_style(at).direction == ParagraphDirection::Auto
        };
        // An empty line is on the side of the paragraph above, as the editor shows it.
        let mut from = line_start;
        while from > 0 && nothing_to_follow(from) {
            from = paragraph::start(&self.text, from - 1);
        }
        ActiveMarks {
            bold: marks & BOLD != 0,
            italic: marks & ITALIC != 0,
            underline: marks & UNDERLINE != 0,
            strike: marks & STRIKE != 0,
            code: marks & CODE != 0,
            color: shared(&selected, |style| style.color),
            highlight: shared(&selected, |style| style.highlight),
            size: shared(&selected, |style| style.size),
            family: shared(&selected, |style| style.family.clone()),
            align: paragraph.align,
            direction: paragraph.direction,
            auto_align_right: auto_align && self.line_is_rtl(from),
            starts_empty: auto_align && nothing_to_follow(from),
            list: is_list_line(self.line_at(line_start)),
            indent: indent_of(self.line_at(line_start)),
            heading: if start == end && line_start == self.text.len() {
                self.typing_style.heading
            } else {
                self.paragraph_heading(line_start)
            },
        }
    }

    /// The separator belongs to the paragraph before it. At EOF the last
    /// paragraph can have no runs at all, even after moving the caret away.
    pub(crate) fn paragraph_style(&self, byte: usize) -> ParagraphStyle {
        paragraph_style_at(&self.text, &self.styles, self.empty_paragraph, byte)
    }

    /// The line that starts at `line_start`, without its line end.
    fn line_at(&self, line_start: usize) -> &str {
        let line = &self.text[line_start..];
        &line[..line.find('\n').unwrap_or(line.len())]
    }

    /// Whether the line that starts at `line_start` goes from right to left, by its direction
    /// or else its first letter.
    pub(crate) fn line_is_rtl(&self, line_start: usize) -> bool {
        let line = line_start..line_start + self.line_at(line_start).len();
        self.paragraph_style(line_start)
            .direction
            .rtl(&direction_text(&self.text, &self.styles, line))
    }

    /// The heading level of the paragraph starting at `line_start`, or 0 for body text, as
    /// list items always are.
    pub(crate) fn paragraph_heading(&self, line_start: usize) -> u8 {
        if is_list_line(self.line_at(line_start)) {
            return 0;
        }
        self.paragraph_content_style(line_start)
            .map_or(0, |style| style.heading.min(MAX_HEADING))
    }

    /// The style a paragraph's own settings are read from: that of its first character after
    /// any indent and list or quote marker, or of its line end when it holds nothing else.
    fn paragraph_content_style(&self, line_start: usize) -> Option<&CharacterStyle> {
        let line = self.line_at(line_start);
        let marker = line_prefix_len(line);
        self.style_at(line_start + marker)
            .or_else(|| self.style_at(line_start))
    }

    pub fn active_link(&self) -> Option<&str> {
        let anchor = valid_offset(&self.text, self.selection.0);
        let cursor = valid_offset(&self.text, self.selection.1);
        let (start, end) = ordered(anchor, cursor);
        if start == end {
            return None;
        }

        let mut links = self
            .styles
            .iter()
            .filter(|run| run.range.start < end && run.range.end > start)
            .filter(|run| {
                self.text[run.range.start.max(start)..run.range.end.min(end)]
                    .chars()
                    .any(|character| !character.is_whitespace())
            })
            .map(|run| run.style.link.as_deref());
        let first = links.next().flatten()?;
        links.all(|link| link == Some(first)).then_some(first)
    }

    pub fn set_link(
        &mut self,
        url: &str,
        source: &str,
        anchor: i32,
        cursor: i32,
    ) -> ComposeSelection {
        self.typing_group_active = false;
        let selection = if source != self.text {
            self.synchronize(source, anchor, cursor)
        } else {
            self.update_selection(anchor, cursor)
        };

        let anchor = valid_offset(&self.text, selection.start);
        let cursor = valid_offset(&self.text, selection.end);
        let (start_byte, end_byte) = ordered(anchor, cursor);
        if start_byte == end_byte {
            return ComposeSelection {
                start: to_i32(start_byte),
                end: to_i32(end_byte),
            };
        }

        let normalized = normalize_link(url).map(Arc::<str>::from);
        let before = self.begin_style_edit(start_byte..end_byte);
        self.typing_override = None;
        self.edit_styles(start_byte, end_byte, |style| {
            // A layout block keeps the links it has, and takes none around it.
            if style.layout().is_none() {
                style.link = normalized.clone();
                style.link_is_auto = false;
            }
        });
        self.selection = (to_i32(start_byte), to_i32(end_byte));
        self.bump_revision();
        self.commit_style_edit(start_byte, before);
        ComposeSelection {
            start: to_i32(start_byte),
            end: to_i32(end_byte),
        }
    }

    /// Editable HTML for drafts, signatures and the clipboard. The outgoing
    /// message resolves automatic direction when it builds the MIME parts.
    pub fn body_html(&self) -> Option<String> {
        self.html_for(&self.text, &self.styles, None, HtmlPurpose::Editable)
    }

    /// [`Self::body_html`], or the HTML for what the user wrote above the original a reply
    /// quotes, without the blank lines the text ends with, with the images `file` gives
    /// another file for written with that one, as photos go out shrunk. They show at the same
    /// size. The HTML of `block` goes above the first line that starts at its offset or after
    /// it, as the block of files shared by link goes in above the signature.
    pub(crate) fn body_html_with(
        &self,
        purpose: HtmlPurpose,
        above_quote: bool,
        block: Option<(usize, &str)>,
        file: impl Fn(&InlineImage) -> Option<Arc<[u8]>>,
    ) -> Option<String> {
        let styles = self
            .styles
            .iter()
            .map(|run| {
                let mut run = run.clone();
                if let Some(image) = run.style.image().cloned()
                    && let Some(data) = file(&image)
                {
                    run.style.embed = Some(Embed::Image(Arc::new(InlineImage {
                        data,
                        ..InlineImage::clone(&image)
                    })));
                }
                run
            })
            .collect::<Vec<_>>();
        let text = if above_quote {
            self.text.trim_end_matches('\n')
        } else {
            &self.text
        };
        self.html_for(text, &styles, block, purpose)
    }

    /// The HTML for `text`, the document's text or the start of it, in `styles`, with the HTML
    /// of `inserted` above the first line that starts at its offset or after it, or at the end.
    fn html_for(
        &self,
        text: &str,
        styles: &[ComposeStyleRun],
        mut inserted: Option<(usize, &str)>,
        purpose: HtmlPurpose,
    ) -> Option<String> {
        if text.trim().is_empty() {
            let styled = self
                .empty_paragraph
                .is_some_and(|style| style != ParagraphStyle::default())
                || styles
                    .iter()
                    .any(|run| run.style.paragraph != ParagraphStyle::default());
            if purpose == HtmlPurpose::Outgoing || !styled {
                return None;
            }
        }

        let mut html = String::with_capacity(text.len());
        let mut open = OpenHtmlBlocks::default();
        for (range, _) in paragraph::lines(text) {
            let line_start = range.start;
            let line = &text[range.clone()];
            if let Some((_, extra)) = inserted.filter(|(at, _)| line_start >= *at) {
                open.close(&mut html);
                html.push_str(extra);
                inserted = None;
            }
            let block = html_line_block(line);
            let indent = indent_of(line);
            let skip = block.map_or(indent, |(_, bytes)| bytes);
            // Tab and Indent go no further in, though pasted text can.
            let indent = indent.min(MAX_INDENT);
            let content = (line_start + skip).min(range.end)..range.end;
            let paragraph = self.paragraph_style(line_start);
            match block.map(|(block, _)| block) {
                Some(LineBlock::List { number }) => {
                    let visible = direction_text(&self.text, styles, content.clone());
                    open.list_item(&mut html, indent, number, &visible, paragraph, purpose);
                    append_inline_html(&mut html, &self.text, styles, content, false);
                    continue;
                }
                Some(LineBlock::Quote) => {
                    open.close_lists(&mut html, 0);
                    if !open.quote {
                        html.push_str("<blockquote>");
                        open.quote = true;
                    }
                }
                None => {
                    open.close(&mut html);
                }
            }
            append_line_html(
                &mut html,
                &self.text,
                styles,
                content,
                HtmlLine {
                    paragraph,
                    purpose,
                    indent,
                    heading: self.paragraph_heading(line_start),
                },
            );
        }
        open.close(&mut html);
        if let Some((_, extra)) = inserted {
            html.push_str(extra);
        }
        Some(html)
    }

    /// Reopens `text`, a saved message's plain text, with the formatting the
    /// HTML `body_html` wrote for it. A message kept as it was sent, taken
    /// back with Undo or not sent, reopens as its HTML wrote it. Returns
    /// `None`, leaving the document untouched, when the HTML holds other
    /// text: markup the composer could not have written, or HTML from
    /// versions that kept neither list numbers nor spacing. Callers then load
    /// the plain text.
    pub fn load_html(&mut self, html: &str, text: &str) -> Option<ComposeSelection> {
        self.reopen_html(html, text, true, WebPictures::LeftOut)?;
        Some(self.selection())
    }

    /// [`Self::load_html`] for a draft, whose pictures on the web keep their place.
    pub(crate) fn load_draft_html(&mut self, html: &str, text: &str) -> Option<ComposeSelection> {
        self.reopen_html(html, text, true, WebPictures::Kept)?;
        Some(self.selection())
    }

    /// Loads what [`crate::compose_paste::draft::read`] read of a draft another app wrote,
    /// into a document with the default text style it was read for.
    pub(crate) fn load_read(
        &mut self,
        text: String,
        styles: Vec<ComposeStyleRun>,
    ) -> ComposeSelection {
        self.reopen(text, styles, None)
    }

    /// The default text style.
    pub(crate) fn base_style(&self) -> &CharacterStyle {
        &self.base
    }

    /// Reopens HTML that another app wrote, for a message edited as new or the description
    /// of an event, with the formatting and images pasting keeps. Returns `None`, leaving the
    /// document untouched, when it holds no text.
    pub fn load_foreign_html(&mut self, html: &str) -> Option<ComposeSelection> {
        let (text, styles) = crate::compose_paste::message_text(html, &self.base)
            .filter(|(text, _)| !text.trim().is_empty())?;
        Some(self.reopen(text, styles, None))
    }

    /// Reopens the start of `text` that `html` holds, up to a line break:
    /// what the user wrote above the original a saved reply quotes. Returns
    /// how much of `text` that is, or `None`, leaving the document
    /// untouched, when the HTML holds other text.
    pub fn load_html_start(&mut self, html: &str, text: &str) -> Option<usize> {
        self.reopen_html(html, text, false, WebPictures::LeftOut)
    }

    /// [`Self::load_html_start`] for a draft, whose pictures on the web keep their place.
    pub(crate) fn load_draft_html_start(&mut self, html: &str, text: &str) -> Option<usize> {
        self.reopen_html(html, text, false, WebPictures::Kept)
    }

    fn reopen_html(
        &mut self,
        html: &str,
        text: &str,
        whole: bool,
        web_pictures: WebPictures,
    ) -> Option<usize> {
        let mut body = import_body_html(html)?;
        if !whole && body.text.trim().is_empty() {
            // Nothing is written above the quote yet, so the plain text is all the quote's
            // (`ComposeQuote::below`). The alignment and direction may already be chosen.
            let chosen = paragraph_style_at(&body.text, &body.styles, body.empty_paragraph, 0);
            self.reopen(String::new(), Vec::new(), Some(chosen));
            return Some(0);
        }
        let end = if let Some(end) = saved_styles(&mut body, text, whole) {
            (body.text, body.styles) = with_whole_quote_markers(&text[..end], body.styles);
            end
        } else {
            sent_document(&body, text, whole)?
        };
        if web_pictures == WebPictures::LeftOut {
            body.leave_out_web_pictures(&|_| false);
        }
        self.reopen(body.text, body.styles, body.empty_paragraph);
        Some(end)
    }

    /// Loads `text` formatted with `styles` as a reopened message: nothing
    /// to undo, and the caret at its end. What's written next keeps the
    /// default text style.
    fn reopen(
        &mut self,
        text: String,
        styles: Vec<ComposeStyleRun>,
        empty_paragraph: Option<ParagraphStyle>,
    ) -> ComposeSelection {
        // A draft's plain text, which its formatting is matched to, can end its lines with
        // CRLF, as mail does on its way.
        let (text, styles) = match with_lf_line_breaks_styled(&text, &styles, &mut []) {
            Some(normalized) => normalized,
            None => (text, styles),
        };
        let revision = self.revision.wrapping_add(1);
        *self = Self {
            text,
            styles,
            revision,
            text_changes_since: revision,
            base: std::mem::take(&mut self.base),
            ..Self::default()
        };
        self.web_pictures = web_addresses(&self.styles);
        self.auto_link_urls();
        self.normalize_paragraphs(0..self.text.len(), None);
        self.empty_paragraph = empty_paragraph;
        let end = to_i32(self.text.len());
        self.update_selection(end, end)
    }

    fn toggle_mark(&mut self, mark: u8, start_byte: usize, end_byte: usize) {
        if start_byte == end_byte {
            self.typing_style.marks ^= mark;
            self.typing_override = Some(start_byte);
            self.bump_revision();
            return;
        }

        let before = self.begin_style_edit(start_byte..end_byte);
        self.typing_override = None;
        let remove = self
            .styles
            .iter()
            .filter(|run| run.range.start < end_byte && run.range.end > start_byte)
            .filter(|run| {
                self.text[run.range.start.max(start_byte)..run.range.end.min(end_byte)]
                    .chars()
                    .any(|character| !character.is_whitespace())
            })
            .all(|run| run.style.marks & mark != 0);
        self.edit_styles(start_byte, end_byte, |style| {
            if remove {
                style.marks &= !mark;
            } else {
                style.marks |= mark;
            }
        });
        self.bump_revision();
        self.commit_style_edit(start_byte, before);
    }

    /// Changes the images from `start_byte` to `end_byte` as one undoable edit.
    fn edit_images(
        &mut self,
        start_byte: usize,
        end_byte: usize,
        mut edit: impl FnMut(&mut InlineImage),
    ) {
        // An edit that changes no image leaves nothing to undo.
        let changes = self
            .styles
            .iter()
            .filter(|run| run.range.start < end_byte && run.range.end > start_byte)
            .filter_map(|run| run.style.image())
            .any(|image| {
                let mut changed = InlineImage::clone(image);
                edit(&mut changed);
                changed != **image
            });
        if !changes {
            return;
        }
        self.set_text_style(start_byte, end_byte, |style| {
            if let Some(image) = style.image() {
                let mut changed = InlineImage::clone(image);
                edit(&mut changed);
                if changed != **image {
                    style.embed = Some(Embed::Image(Arc::new(changed)));
                }
            }
        });
    }

    /// Changes the style of the text from `start_byte` to `end_byte` as one undoable edit, or
    /// of what's typed next at a caret.
    fn set_text_style(
        &mut self,
        start_byte: usize,
        end_byte: usize,
        mut edit: impl FnMut(&mut CharacterStyle),
    ) {
        if start_byte == end_byte {
            edit(&mut self.typing_style);
            self.typing_override = Some(start_byte);
            self.bump_revision();
            return;
        }
        let before = self.begin_style_edit(start_byte..end_byte);
        self.typing_override = None;
        self.edit_styles(start_byte, end_byte, edit);
        self.bump_revision();
        self.commit_style_edit(start_byte, before);
    }

    /// One edit for all touched paragraphs. Each retains the property the command
    /// leaves alone, even when the selection contains a mix of directions or alignments.
    fn format_paragraphs(&mut self, selection: Range<usize>, edit: impl Fn(&mut ParagraphStyle)) {
        let range = paragraph::selected(&self.text, selection);
        let before = self.begin_style_edit(range.clone());
        if range.is_empty() {
            let mut paragraph = self.paragraph_style(range.start);
            edit(&mut paragraph);
            self.empty_paragraph = Some(paragraph);
        } else {
            self.edit_styles(range.start, range.end, |style| edit(&mut style.paragraph));
        }
        self.typing_style.paragraph = self.paragraph_style(range.start);
        self.bump_revision();
        self.commit_style_edit(range.start, before);
    }

    /// Makes the paragraphs from `start_byte` to `end_byte` headings at `level`, or body text
    /// at 0 or when all of them are already at that level. List items stay body text.
    fn set_heading(&mut self, start_byte: usize, end_byte: usize, level: u8) {
        let first = self.text[..start_byte]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let end_probe = if end_byte > start_byte && self.text[..end_byte].ends_with('\n') {
            end_byte - 1
        } else {
            end_byte
        };
        let last = self.text[end_probe..]
            .find('\n')
            .map_or(self.text.len(), |index| end_probe + index + 1);
        let mut lines = Vec::new();
        let mut line_start = first;
        loop {
            let line_end = self.text[line_start..]
                .find('\n')
                .map_or(self.text.len(), |index| line_start + index + 1);
            if !is_list_line(self.line_at(line_start)) {
                lines.push(line_start..line_end);
            }
            if line_end >= last || line_end <= line_start {
                break;
            }
            line_start = line_end;
        }
        let at_end = first == self.text.len();
        let current = |document: &Self, line: &Range<usize>| {
            if line.is_empty() && at_end {
                document.typing_style.heading
            } else {
                document.paragraph_heading(line.start)
            }
        };
        let level = level.min(MAX_HEADING);
        let level = if level > 0 && lines.iter().all(|line| current(self, line) == level) {
            0
        } else {
            level
        };
        self.typing_style.heading = level;
        if first == last {
            self.typing_override = Some(start_byte);
            self.bump_revision();
            return;
        }
        // Nothing changes, as in a list item, so there's nothing to undo or save.
        if lines.iter().all(|line| current(self, line) == level) {
            return;
        }
        let before = self.begin_style_edit(first..last);
        for line in lines {
            self.edit_styles(line.start, line.end, |style| style.heading = level);
        }
        self.bump_revision();
        self.commit_style_edit(first, before);
    }

    /// Reconcile just the paragraphs touched by a text edit. When a deletion
    /// joins two, the first keeps its settings. An empty first paragraph goes
    /// with its line end instead, and the text below it keeps its own.
    /// Inserted text brings its settings, but the text after it keeps those it
    /// had. An empty line that it fills or ends lends it its settings.
    ///
    /// `before` is the document before the edit, with the range that the text
    /// in `range` replaced.
    fn normalize_paragraphs(
        &mut self,
        range: Range<usize>,
        before: Option<(&Snapshot, Range<usize>)>,
    ) {
        let start = paragraph::start(&self.text, range.start);
        let whole_line = start == range.start;
        let mut deletion = None;
        let mut insertion = None;
        if let Some((old, replaced)) = before {
            let style = |at| paragraph_style_at(&old.text, &old.styles, old.empty_paragraph, at);
            let first = style(replaced.start);
            if !range.is_empty() {
                // The text after the edit keeps the settings it had, unless it goes on with text
                // above the edit rather than only a marker.
                let line = paragraph::start(&self.text, range.end);
                let above = self.text.get(line..range.start).unwrap_or_default();
                let kept = if line_prefix_len(above) == above.len() {
                    replaced.end
                } else {
                    replaced.start
                };
                let heading = style_at_runs(&old.styles, kept).map_or(0, |run| run.heading);
                let more = old.text[replaced.end..].starts_with(|c| !paragraph::is_break(c));
                // A line with nothing in it yet lends its settings to what goes in.
                let lends = whole_line && !more && replaced.is_empty();
                insertion = Some((first, more.then(|| (style(kept), heading)), lends));
            } else if replaced.start < old.text.len() {
                let joins = old.text[replaced.start..].starts_with(paragraph::is_break);
                let kept = if joins && whole_line {
                    style(replaced.end)
                } else {
                    first
                };
                deletion = Some((kept, joins));
            }
        }
        let starts_line = self.text[range.start..].starts_with(paragraph::is_break);
        if range.end == self.text.len() {
            self.empty_paragraph = deletion
                .filter(|_| start == self.text.len())
                .map(|(style, _)| style);
        }
        let joined = deletion.filter(|(_, joins)| *joins).map(|(style, _)| style);
        let mut changes = Vec::new();
        for (line, after) in paragraph::lines(&self.text[start..]) {
            let from = start + line.start;
            if from == self.text.len() {
                break;
            }
            let end = start + after;
            let own = self
                .paragraph_content_style(from)
                .map_or_else(|| self.paragraph_style(from), |style| style.paragraph);
            let mut heading = self.paragraph_heading(from);
            let paragraph = match (joined, insertion) {
                (Some(style), _) => style,
                (None, Some((_, Some((rest, level)), _))) if start + line.end >= range.end => {
                    if !is_list_line(self.line_at(from)) {
                        heading = level;
                    }
                    rest
                }
                (None, Some((first, _, lends)))
                    if (lends && !starts_line) || (whole_line && starts_line && from == start) =>
                {
                    own.or(first)
                }
                _ => own,
            };
            let first = self.styles.partition_point(|run| run.range.end <= from);
            if self.styles[first..]
                .iter()
                .take_while(|run| run.range.start < end)
                .any(|run| run.style.paragraph != paragraph || run.style.heading != heading)
            {
                changes.push((from..end, paragraph, heading));
            }
            if end > range.end {
                break;
            }
        }
        for (line, paragraph, heading) in changes {
            self.edit_styles(line.start, line.end, |style| {
                style.paragraph = paragraph;
                style.heading = heading;
            });
        }
    }

    /// Makes the lines from `start_byte` to `end_byte` list items or quotes, or plain lines
    /// again when all of them are of that `kind`. The caret and the ends of a selection stay at
    /// the text they're at. One in a line's indent or marker goes behind the new marker, where
    /// the item's text starts.
    fn toggle_block(
        &mut self,
        kind: BlockKind,
        start_byte: usize,
        end_byte: usize,
    ) -> ComposeSelection {
        let start_line = self.text.as_bytes()[..start_byte]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count();
        let end_probe = if end_byte > start_byte {
            end_byte - 1
        } else {
            end_byte
        };
        let end_line = self.text.as_bytes()[..end_probe]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count();
        let all_target = self
            .text
            .split('\n')
            .skip(start_line)
            .take(end_line - start_line + 1)
            .all(|line| block_prefix_text(line).is_some_and(|(current, _)| current == kind));
        let selection =
            [self.selection.0, self.selection.1].map(|offset| valid_offset(&self.text, offset));
        let caret = start_byte == end_byte;
        let last = self.paragraph_style(self.text.len());
        let before = self.take_snapshot();
        self.typing_override = None;
        let text_capacity = before
            .text
            .split('\n')
            .enumerate()
            .skip(start_line)
            .take(end_line - start_line + 1)
            .fold(before.text.len(), |size, (index, line)| {
                let removed = block_prefix_text(line).map_or(0, |(_, bytes)| bytes);
                let added = if all_target {
                    0
                } else {
                    block_marker_len(kind, index - start_line + 1)
                };
                size - removed + added
            });
        let mut text = String::with_capacity(text_capacity);
        let mut styles = Vec::with_capacity(before.styles.len());
        let mut source_start = 0;
        let mut start = 0;
        let mut end = 0;
        let [mut anchor, mut cursor] = selection;
        for (index, line) in before.text.split('\n').enumerate() {
            if index > 0 {
                // A line end keeps its style, which holds an empty paragraph's alignment.
                let byte = text.len();
                text.push('\n');
                let style = style_at_runs(&before.styles, source_start - 1)
                    .cloned()
                    .unwrap_or_default();
                push_style_run(&mut styles, byte..text.len(), style);
            }
            if index == start_line {
                start = text.len();
            }
            let selected = (start_line..=end_line).contains(&index);
            let skip = if selected { line_prefix_len(line) } else { 0 };
            let content_start = source_start + skip;
            let content_end = source_start + line.len();
            if selected {
                // The line keeps its indent.
                let byte = text.len();
                text.extend(std::iter::repeat_n(INDENT, indent_of(line)));
                if !all_target {
                    append_block_marker(&mut text, kind, index - start_line + 1);
                }
                let mut style = CharacterStyle::default();
                if caret && content_start == content_end {
                    // An empty item holds the paragraph settings of what's typed in it.
                    style.paragraph = before.typing_style.paragraph;
                    style.heading = before.typing_style.heading;
                }
                push_style_run(&mut styles, byte..text.len(), style);
            }
            let destination_start = text.len();
            for (offset, original) in [&mut anchor, &mut cursor].into_iter().zip(selection) {
                if (source_start..=content_end).contains(&original) {
                    *offset = destination_start + original.saturating_sub(content_start);
                }
            }
            text.push_str(&before.text[content_start..content_end]);
            let first = before
                .styles
                .partition_point(|run| run.range.end <= content_start);
            for run in before.styles[first..]
                .iter()
                .take_while(|run| run.range.start < content_end)
            {
                let first_byte =
                    run.range.start.max(content_start) - content_start + destination_start;
                let last_byte = run.range.end.min(content_end) - content_start + destination_start;
                push_style_run(&mut styles, first_byte..last_byte, run.style.clone());
            }
            if index == end_line {
                end = text.len();
            }
            source_start += line.len() + 1;
        }
        // Numbered items count on from those above them at their indent.
        let renumbering = list_renumbering(&text, start..end);
        let mut offsets = [start, end, anchor, cursor];
        splice_plain(&mut text, &mut styles, &renumbering, &mut offsets);
        let [start, end, anchor, cursor] = offsets;
        self.text = text;
        self.styles = styles;
        self.normalize_paragraphs(start..end, None);
        // Removing the final marker may leave its paragraph with no runs.
        if end == self.text.len() && (self.text.is_empty() || self.text.ends_with('\n')) {
            self.empty_paragraph = Some(last);
        }
        self.bump_revision();
        self.selection = (to_i32(anchor), to_i32(cursor));
        // Formatting chosen at the caret is for what's typed there next.
        self.typing_override = before.typing_override.filter(|_| caret).map(|_| cursor);
        self.commit_edit(before);
        self.selection()
    }

    /// Moves the paragraphs from `start_byte` to `end_byte` a step in, or out when `outward`, as
    /// Indent and Outdent do. A list item goes in as an item of a list nested in the one
    /// above it, and its list's numbers follow.
    fn indent_lines(
        &mut self,
        start_byte: usize,
        end_byte: usize,
        outward: bool,
    ) -> ComposeSelection {
        let first = self.text[..start_byte]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        // A selection that ends where a paragraph starts leaves that paragraph alone.
        let end_probe = if end_byte > start_byte && self.text[..end_byte].ends_with('\n') {
            end_byte - 1
        } else {
            end_byte
        };
        let mut edits = Vec::new();
        let mut line_start = first;
        loop {
            let line_end = self.text[line_start..]
                .find('\n')
                .map_or(self.text.len(), |index| line_start + index);
            let indent = indent_of(&self.text[line_start..line_end]);
            if outward && indent > 0 {
                edits.push((line_start..line_start + 1, String::new()));
            } else if !outward && indent < MAX_INDENT {
                edits.push((line_start..line_start, INDENT.to_string()));
            }
            if line_end >= end_probe || line_end == self.text.len() {
                break;
            }
            line_start = line_end + 1;
        }
        let selection = (
            valid_offset(&self.text, self.selection.0),
            valid_offset(&self.text, self.selection.1),
        );
        if edits.is_empty() {
            return self.selection();
        }
        let before = self.take_snapshot();
        let mut text = before.text.clone();
        let mut styles = before.styles.clone();
        let mut offsets = [start_byte, end_byte, selection.0, selection.1];
        // Lines that a selection starts at go in whole.
        splice_plain(&mut text, &mut styles, &edits, &mut offsets);
        for (offset, original) in offsets.iter_mut().zip([start_byte, end_byte]) {
            if original == first {
                *offset = first;
            }
        }
        let renumbering = list_renumbering(&text, offsets[0]..offsets[1]);
        splice_plain(&mut text, &mut styles, &renumbering, &mut offsets);
        let [start, end, _, cursor] = offsets;
        self.text = text;
        self.styles = styles;
        self.typing_override = None;
        self.normalize_paragraphs(start..end, None);
        self.bump_revision();
        let (anchor, cursor) = if start_byte == end_byte {
            (cursor, cursor)
        } else if selection.0 <= selection.1 {
            (start, end)
        } else {
            (end, start)
        };
        self.selection = (to_i32(anchor), to_i32(cursor));
        self.commit_edit(before);
        self.selection()
    }

    /// Puts a horizontal line in place of the selection, on a line of its own, and the caret
    /// on the line after it.
    fn insert_rule(&mut self, start: usize, end: usize) -> ComposeSelection {
        let Some(block) = LayoutBlock::new(RULE_HTML) else {
            return self.selection();
        };
        let mut text = String::new();
        let mut runs = Vec::new();
        if start > 0 && !self.text[..start].ends_with('\n') {
            text.push('\n');
        }
        let placeholder = text.len();
        text.push(OBJECT_PLACEHOLDER);
        runs.push(ComposeStyleRun {
            range: 0..placeholder,
            style: CharacterStyle::default(),
        });
        runs.push(ComposeStyleRun {
            range: placeholder..text.len(),
            style: layout_style(block),
        });
        text.push('\n');
        runs.push(ComposeStyleRun {
            range: text.len() - 1..text.len(),
            style: CharacterStyle::default(),
        });
        runs.retain(|run| !run.range.is_empty());
        let caret = start + text.len();
        self.replace_runs(start..end, &text, &runs, None, caret)
    }

    fn auto_link_urls(&mut self) {
        for run in &mut self.styles {
            let style = &mut run.style;
            if style.link_is_auto {
                style.link = None;
                style.link_is_auto = false;
            }
        }
        self.merge_styles();

        for range in typed_urls(&self.text).collect::<Vec<_>>() {
            let link = Arc::<str>::from(&self.text[range.clone()]);
            self.edit_styles(range.start, range.end, |style| {
                if style.link.is_none() || style.link_is_auto {
                    style.link = Some(link.clone());
                    style.link_is_auto = true;
                }
            });
        }
    }

    fn style_at(&self, byte: usize) -> Option<&CharacterStyle> {
        style_at_runs(&self.styles, byte)
    }

    fn replace_style_runs(&mut self, start: usize, end: usize, inserted: &[ComposeStyleRun]) {
        self.styles = replaced_style_runs(&self.styles, start, end, inserted);
    }

    fn edit_styles(&mut self, start: usize, end: usize, mut edit: impl FnMut(&mut CharacterStyle)) {
        split_style_run_at(&mut self.styles, start);
        split_style_run_at(&mut self.styles, end);
        for run in &mut self.styles {
            if run.range.start >= start && run.range.end <= end {
                edit(&mut run.style);
            }
        }
        self.merge_styles();
    }

    fn merge_styles(&mut self) {
        self.styles.dedup_by(|next, previous| {
            if previous.range.end == next.range.start && previous.style == next.style {
                previous.range.end = next.range.end;
                true
            } else {
                false
            }
        });
    }

    fn take_snapshot(&mut self) -> Snapshot {
        Snapshot {
            text: std::mem::take(&mut self.text),
            styles: std::mem::take(&mut self.styles),
            empty_paragraph: self.empty_paragraph,
            typing_style: self.typing_style.clone(),
            typing_override: self.typing_override,
            selection: self.selection,
        }
    }

    fn begin_style_edit(&self, range: Range<usize>) -> StyleEditBefore {
        StyleEditBefore {
            fragment: EditFragment {
                text: Arc::from(""),
                span_len: range.end - range.start,
                empty_paragraph: self.empty_paragraph,
                styles: style_fragment(&self.styles, range),
            },
            typing_style: self.typing_style.clone(),
            typing_override: self.typing_override,
            selection: self.selection,
        }
    }

    fn commit_style_edit(&mut self, start: usize, before: StyleEditBefore) {
        let end = start + before.fragment.span_len;
        let after = EditFragment {
            text: before.fragment.text.clone(),
            span_len: before.fragment.span_len,
            empty_paragraph: self.empty_paragraph,
            styles: style_fragment(&self.styles, start..end),
        };
        let retained_bytes = transaction_bytes(&before.fragment, &after);
        self.push_transaction(EditTransaction {
            start,
            before: before.fragment,
            after,
            before_typing_style: before.typing_style,
            after_typing_style: self.typing_style.clone(),
            before_typing_override: before.typing_override,
            after_typing_override: self.typing_override,
            before_selection: before.selection,
            after_selection: self.selection,
            retained_bytes,
            mark: None,
        });
    }

    fn commit_edit(&mut self, before: Snapshot) {
        self.commit_edit_with_key(before, "");
    }

    fn commit_edit_with_key(&mut self, before: Snapshot, key_text: &str) {
        let (start, old_end, new_end) =
            text_change_ranges(&before.text, &self.text, self.selection.1);
        if old_end > start || new_end > start {
            self.record_text_change(start, old_end, new_end);
        }
        let (start, before_end, after_end) =
            changed_ranges(&before.text, &before.styles, &self.text, &self.styles);
        let before_fragment = edit_fragment(
            &before.text,
            &before.styles,
            start..before_end,
            before.empty_paragraph,
        );
        let after_fragment = edit_fragment(
            &self.text,
            &self.styles,
            start..after_end,
            self.empty_paragraph,
        );
        let retained_bytes = transaction_bytes(&before_fragment, &after_fragment);
        self.push_key_transaction(
            EditTransaction {
                start,
                before: before_fragment,
                after: after_fragment,
                before_typing_style: before.typing_style,
                after_typing_style: self.typing_style.clone(),
                before_typing_override: before.typing_override,
                after_typing_override: self.typing_override,
                before_selection: before.selection,
                after_selection: self.selection,
                retained_bytes,
                mark: None,
            },
            key_text,
        );
    }

    fn push_transaction(&mut self, transaction: EditTransaction) {
        self.typing_group_active = false;
        self.redo.clear();
        self.undo.push_back(transaction);
        self.trim_history();
    }

    fn push_key_transaction(&mut self, transaction: EditTransaction, key_text: &str) {
        let eligible = is_ordinary_typing(&transaction, key_text);
        self.redo.clear();
        if eligible
            && self.typing_group_active
            && let Some(previous) = self.undo.back_mut()
            && can_group_typing(previous, &transaction)
        {
            let mut text =
                String::with_capacity(previous.after.text.len() + transaction.after.text.len());
            text.push_str(&previous.after.text);
            text.push_str(&transaction.after.text);
            previous.after.text = Arc::from(text);
            previous.after.span_len += transaction.after.span_len;
            previous.after.empty_paragraph = transaction.after.empty_paragraph;
            previous.after.styles[0].range.end = previous.after.span_len;
            previous.after_typing_style = transaction.after_typing_style;
            previous.after_typing_override = transaction.after_typing_override;
            previous.after_selection = transaction.after_selection;
            previous.retained_bytes = transaction_bytes(&previous.before, &previous.after);
            self.trim_history();
            return;
        }
        self.typing_group_active = eligible;
        self.undo.push_back(transaction);
        self.trim_history();
    }

    fn apply_transaction(&mut self, transaction: &EditTransaction, redo: bool) {
        let (removed, inserted, typing_style, typing_override, selection) = if redo {
            (
                &transaction.before,
                &transaction.after,
                &transaction.after_typing_style,
                transaction.after_typing_override,
                transaction.after_selection,
            )
        } else {
            (
                &transaction.after,
                &transaction.before,
                &transaction.before_typing_style,
                transaction.before_typing_override,
                transaction.before_selection,
            )
        };
        let range = transaction.start..transaction.start + removed.span_len;
        debug_assert_eq!(
            inserted.styles.last().map_or(0, |run| run.range.end),
            inserted.span_len
        );
        self.replace_style_runs(range.start, range.end, &inserted.styles);
        let text_changed = !Arc::ptr_eq(&transaction.before.text, &transaction.after.text);
        if text_changed {
            debug_assert_eq!(removed.span_len, removed.text.len());
            debug_assert_eq!(inserted.span_len, inserted.text.len());
            self.text
                .replace_range(range.clone(), inserted.text.as_ref());
        } else {
            debug_assert_eq!(transaction.before.span_len, transaction.after.span_len);
        }
        self.empty_paragraph = inserted.empty_paragraph;
        self.typing_style = typing_style.clone();
        self.typing_override = typing_override;
        self.selection = selection;
        self.bump_revision();
        if text_changed {
            self.record_text_change(range.start, range.end, range.start + inserted.span_len);
        }
    }

    fn trim_history(&mut self) {
        while self.undo.len() + self.redo.len() > MAX_HISTORY
            || self.history_retained_bytes() > MAX_HISTORY_BYTES
                && self.undo.len() + self.redo.len() > 1
        {
            if !self.undo.is_empty() {
                self.undo.pop_front();
            } else {
                self.redo.pop_front();
            }
        }
    }

    fn history_retained_bytes(&self) -> usize {
        self.undo
            .iter()
            .chain(&self.redo)
            .map(|snapshot| snapshot.retained_bytes)
            .sum()
    }

    fn bump_revision(&mut self) {
        // The editor lays out and counts lines by LF alone.
        debug_assert!(
            !self.text.contains(is_other_line_break),
            "a line break other than LF got into the text"
        );
        self.revision = self.revision.wrapping_add(1);
    }
}

/// The settings of the paragraph at `byte`. No run holds those of an empty last paragraph: it
/// has its own in `empty`, or else goes on with those of the paragraph above it.
fn paragraph_style_at(
    text: &str,
    runs: &[ComposeStyleRun],
    empty: Option<ParagraphStyle>,
    byte: usize,
) -> ParagraphStyle {
    if byte == text.len() {
        return empty
            .or_else(|| runs.last().map(|run| run.style.paragraph))
            .unwrap_or_default();
    }
    style_at_runs(runs, byte).map_or_else(ParagraphStyle::default, |style| style.paragraph)
}

fn style_at_runs(runs: &[ComposeStyleRun], byte: usize) -> Option<&CharacterStyle> {
    let index = runs.partition_point(|run| run.range.end <= byte);
    runs.get(index)
        .filter(|run| run.range.start <= byte)
        .map(|run| &run.style)
}

fn replaced_style_runs(
    old: &[ComposeStyleRun],
    start: usize,
    end: usize,
    inserted: &[ComposeStyleRun],
) -> Vec<ComposeStyleRun> {
    let inserted_len = inserted.last().map_or(0, |run| run.range.end);
    let prefix_end = old.partition_point(|run| run.range.start < start);
    let suffix_start = old.partition_point(|run| run.range.end <= end);
    let mut styles = Vec::with_capacity(prefix_end + inserted.len() + old.len() - suffix_start);
    for run in &old[..prefix_end] {
        if run.range.start < start {
            push_style_run(
                &mut styles,
                run.range.start..run.range.end.min(start),
                run.style.clone(),
            );
        }
    }
    for run in inserted {
        push_style_run(
            &mut styles,
            start + run.range.start..start + run.range.end,
            run.style.clone(),
        );
    }
    for run in &old[suffix_start..] {
        if run.range.end > end {
            push_style_run(
                &mut styles,
                start + inserted_len + run.range.start.max(end) - end
                    ..start + inserted_len + run.range.end - end,
                run.style.clone(),
            );
        }
    }
    styles
}

/// Replaces each range of `text` in `edits`, which come in order and don't overlap, with its
/// text in the default style, as markers and indents are, and moves `offsets` with the text
/// around them. An offset in a replaced range stays at most as far into it as what goes in.
fn splice_plain(
    text: &mut String,
    styles: &mut Vec<ComposeStyleRun>,
    edits: &[(Range<usize>, String)],
    offsets: &mut [usize],
) {
    for (range, inserted) in edits.iter().rev() {
        let runs = [ComposeStyleRun {
            range: 0..inserted.len(),
            style: CharacterStyle::default(),
        }];
        let runs = if inserted.is_empty() {
            &runs[..0]
        } else {
            &runs[..]
        };
        *styles = replaced_style_runs(styles, range.start, range.end, runs);
        text.replace_range(range.clone(), inserted);
        for offset in offsets.iter_mut() {
            if *offset >= range.end {
                *offset = *offset - range.len() + inserted.len();
            } else if *offset > range.start {
                *offset = range.start + (*offset - range.start).min(inserted.len());
            }
        }
    }
}

fn text_change_ranges(before: &str, after: &str, caret: i32) -> (usize, usize, usize) {
    if let Some(edit) = paragraph::edit_at_caret(before, after, caret) {
        return edit;
    }
    let before_bytes = before.as_bytes();
    let after_bytes = after.as_bytes();
    let mut start = before_bytes
        .iter()
        .zip(after_bytes)
        .take_while(|(old, new)| old == new)
        .count();
    while !before.is_char_boundary(start) || !after.is_char_boundary(start) {
        start -= 1;
    }
    let mut suffix = 0;
    let limit = (before.len() - start).min(after.len() - start);
    while suffix < limit
        && before_bytes[before.len() - suffix - 1] == after_bytes[after.len() - suffix - 1]
    {
        suffix += 1;
    }
    while !before.is_char_boundary(before.len() - suffix)
        || !after.is_char_boundary(after.len() - suffix)
    {
        suffix -= 1;
    }
    (start, before.len() - suffix, after.len() - suffix)
}

fn changed_ranges(
    before_text: &str,
    before_styles: &[ComposeStyleRun],
    after_text: &str,
    after_styles: &[ComposeStyleRun],
) -> (usize, usize, usize) {
    let before_bytes = before_text.as_bytes();
    let after_bytes = after_text.as_bytes();
    let mut text_prefix = before_bytes
        .iter()
        .zip(after_bytes)
        .take_while(|(before, after)| before == after)
        .count();
    while !before_text.is_char_boundary(text_prefix) || !after_text.is_char_boundary(text_prefix) {
        text_prefix -= 1;
    }

    let mut start = 0;
    while start < text_prefix {
        let before_run =
            &before_styles[before_styles.partition_point(|run| run.range.end <= start)];
        let after_run = &after_styles[after_styles.partition_point(|run| run.range.end <= start)];
        if before_run.style != after_run.style {
            break;
        }
        start = text_prefix
            .min(before_run.range.end)
            .min(after_run.range.end);
    }

    let mut text_suffix = 0;
    let suffix_limit = (before_text.len() - start).min(after_text.len() - start);
    while text_suffix < suffix_limit
        && before_bytes[before_bytes.len() - text_suffix - 1]
            == after_bytes[after_bytes.len() - text_suffix - 1]
    {
        text_suffix += 1;
    }
    while !before_text.is_char_boundary(before_text.len() - text_suffix)
        || !after_text.is_char_boundary(after_text.len() - text_suffix)
    {
        text_suffix -= 1;
    }

    let mut style_suffix = 0;
    while style_suffix < text_suffix {
        let before_pos = before_text.len() - style_suffix - 1;
        let after_pos = after_text.len() - style_suffix - 1;
        let before_run =
            &before_styles[before_styles.partition_point(|run| run.range.end <= before_pos)];
        let after_run =
            &after_styles[after_styles.partition_point(|run| run.range.end <= after_pos)];
        if before_run.style != after_run.style {
            break;
        }
        let step = (text_suffix - style_suffix)
            .min(before_text.len() - style_suffix - before_run.range.start)
            .min(after_text.len() - style_suffix - after_run.range.start);
        style_suffix += step;
    }

    (
        start,
        before_text.len() - style_suffix,
        after_text.len() - style_suffix,
    )
}

fn edit_fragment(
    text: &str,
    styles: &[ComposeStyleRun],
    range: Range<usize>,
    empty_paragraph: Option<ParagraphStyle>,
) -> EditFragment {
    EditFragment {
        text: Arc::from(&text[range.clone()]),
        span_len: range.end - range.start,
        empty_paragraph,
        styles: style_fragment(styles, range),
    }
}

fn style_fragment(styles: &[ComposeStyleRun], range: Range<usize>) -> Vec<ComposeStyleRun> {
    let first = styles.partition_point(|run| run.range.end <= range.start);
    let end = styles
        .partition_point(|run| run.range.start < range.end)
        .max(first);
    let mut fragment_styles = Vec::with_capacity(end - first);
    for run in &styles[first..end] {
        if run.range.start < range.end && run.range.end > range.start {
            push_style_run(
                &mut fragment_styles,
                run.range.start.max(range.start) - range.start
                    ..run.range.end.min(range.end) - range.start,
                run.style.clone(),
            );
        }
    }
    fragment_styles
}

fn fragment_text_bytes(text: &Arc<str>) -> usize {
    text.len() + 2 * std::mem::size_of::<usize>()
}

fn count_style_links(style: &CharacterStyle, seen: &mut HashSet<usize>, bytes: &mut usize) {
    if let Some(link) = &style.link
        && seen.insert(Arc::as_ptr(link) as *const u8 as usize)
    {
        *bytes += fragment_text_bytes(link);
    }
}

fn transaction_bytes(before: &EditFragment, after: &EditFragment) -> usize {
    let mut bytes = fragment_text_bytes(&before.text)
        + (before.styles.capacity() + after.styles.capacity())
            * std::mem::size_of::<ComposeStyleRun>();
    if !Arc::ptr_eq(&before.text, &after.text) {
        bytes += fragment_text_bytes(&after.text);
    }
    let mut seen_links = HashSet::new();
    for run in before.styles.iter().chain(&after.styles) {
        count_style_links(&run.style, &mut seen_links, &mut bytes);
    }
    bytes
}

fn is_ordinary_typing(transaction: &EditTransaction, key_text: &str) -> bool {
    let mut characters = key_text.chars();
    let Some(character) = characters.next() else {
        return false;
    };
    character.is_alphanumeric()
        && characters.next().is_none()
        && transaction.before_selection == (to_i32(transaction.start), to_i32(transaction.start))
        && transaction.before.span_len == 0
        && transaction.before.text.is_empty()
        && transaction.after.text.as_ref() == key_text
        && transaction.after.span_len == key_text.len()
        && transaction.after.styles.len() == 1
        && transaction.after.styles[0].range == (0..key_text.len())
        && transaction.after.styles[0].style == transaction.before_typing_style
        && transaction.after_typing_style == transaction.before_typing_style
        && transaction.after_typing_override == transaction.before_typing_override
        && transaction.after_selection
            == (
                to_i32(transaction.start + key_text.len()),
                to_i32(transaction.start + key_text.len()),
            )
}

fn can_group_typing(previous: &EditTransaction, next: &EditTransaction) -> bool {
    previous.before.span_len == 0
        && previous.after.styles.len() == 1
        && previous.after.span_len + next.after.span_len <= MAX_TYPING_GROUP_BYTES
        && previous.start + previous.after.span_len == next.start
        && previous.after.styles[0].style == next.after.styles[0].style
        && previous.after_selection == next.before_selection
        && previous.after_typing_style == next.before_typing_style
        && previous.after_typing_override == next.before_typing_override
}

fn push_style_run(runs: &mut Vec<ComposeStyleRun>, range: Range<usize>, style: CharacterStyle) {
    if range.is_empty() {
        return;
    }
    if let Some(last) = runs.last_mut() {
        debug_assert_eq!(last.range.end, range.start);
        if last.range.end == range.start && last.style == style {
            last.range.end = range.end;
            return;
        }
    }
    runs.push(ComposeStyleRun { range, style });
}

fn split_style_run_at(runs: &mut Vec<ComposeStyleRun>, byte: usize) {
    if let Some(index) = runs
        .iter()
        .position(|run| run.range.start < byte && byte < run.range.end)
    {
        let original_end = runs[index].range.end;
        let style = runs[index].style.clone();
        runs[index].range.end = byte;
        runs.insert(
            index + 1,
            ComposeStyleRun {
                range: byte..original_end,
                style,
            },
        );
    }
}

fn normalize_link(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value.starts_with("https://") || value.starts_with("http://") || value.starts_with("mailto:")
    {
        Some(value.to_owned())
    } else {
        Some(format!("https://{value}"))
    }
}

/// Extends a block marker when the only edit is pressing Enter at the end of
/// a list/quote line. Enter on an empty item exits the block, matching common
/// mail editors.
/// `caret` is where the caret is in `new_text`, after the line end Enter typed.
fn continue_list_edit(old_text: &str, new_text: &str, caret: usize) -> Option<(String, i32)> {
    if new_text.len() != old_text.len() + 1 {
        return None;
    }
    // Enter at the end of a line before another reads as a line end after that line's own,
    // so the caret says which line it ended.
    let (insertion, _, _) = text_change_ranges(old_text, new_text, to_i32(caret));
    if !old_text.is_char_boundary(insertion)
        || new_text.as_bytes().get(insertion) != Some(&b'\n')
        || old_text[insertion..] != new_text[insertion + 1..]
    {
        return None;
    }

    let line_start = paragraph::start(old_text, insertion);
    let line = &old_text[line_start..insertion];
    let indent = indent_of(line);
    let Some((kind, prefix_len)) = block_prefix_text(line) else {
        // An indented paragraph's next line starts as far in.
        if indent == 0 || insertion == line_start {
            return None;
        }
        let mut text = String::with_capacity(new_text.len() + indent);
        text.push_str(&new_text[..insertion + 1]);
        text.extend(std::iter::repeat_n(INDENT, indent));
        text.push_str(&new_text[insertion + 1..]);
        return Some((text, to_i32(insertion + 1 + indent)));
    };
    let content_is_empty = line[prefix_len..].chars().all(char::is_whitespace);
    if content_is_empty && indent > 0 && kind != BlockKind::Quote {
        // Enter in an empty item of a nested list moves it out a step, as the next item of the
        // list around it.
        let (kind, number) =
            outer_item(&old_text[..line_start.saturating_sub(1)], indent - 1).unwrap_or((kind, 1));
        let mut text = String::with_capacity(new_text.len());
        text.push_str(&new_text[..line_start]);
        text.extend(std::iter::repeat_n(INDENT, indent - 1));
        append_block_marker(&mut text, kind, number as usize);
        let caret = text.len();
        text.push_str(&new_text[insertion + 1..]);
        return Some((text, to_i32(caret)));
    }
    if content_is_empty {
        let mut text = String::with_capacity(new_text.len() - (insertion + 1 - line_start));
        text.push_str(&new_text[..line_start]);
        text.push_str(&new_text[insertion + 1..]);
        return Some((text, to_i32(line_start)));
    }

    let number = if kind == BlockKind::Number {
        item_number(line).map_or(1, |(number, _)| number.saturating_add(1)) as usize
    } else {
        1
    };
    let marker_len = indent + block_marker_len(kind, number);
    let mut text = String::with_capacity(new_text.len() + marker_len);
    text.push_str(&new_text[..insertion + 1]);
    text.extend(std::iter::repeat_n(INDENT, indent));
    append_block_marker(&mut text, kind, number);
    text.push_str(&new_text[insertion + 1..]);
    Some((text, to_i32(insertion + 1 + marker_len)))
}

/// The kind and number of an item that goes at `indent` below `above`, in the list above:
/// that of the last item at that indent, one on if it's numbered, or `None` when the list has
/// none there.
fn outer_item(above: &str, indent: usize) -> Option<(BlockKind, u64)> {
    for line in above.split('\n').rev() {
        if !is_list_line(line) || indent_of(line) < indent {
            break;
        }
        if indent_of(line) == indent {
            let (kind, _) = block_prefix_text(line)?;
            let number = item_number(line).map_or(1, |(number, _)| number.saturating_add(1));
            return Some((kind, number));
        }
    }
    None
}

fn block_marker_len(kind: BlockKind, number: usize) -> usize {
    match kind {
        BlockKind::Bullet => "• ".len(),
        BlockKind::Quote => QUOTE_MARKER.len(),
        BlockKind::Number => number.checked_ilog10().unwrap_or(0) as usize + 3,
    }
}

fn append_block_marker(text: &mut String, kind: BlockKind, number: usize) {
    match kind {
        BlockKind::Bullet => text.push_str("• "),
        BlockKind::Quote => text.push_str(QUOTE_MARKER),
        BlockKind::Number => {
            use std::fmt::Write;
            write!(text, "{number}. ").expect("writing to a String cannot fail");
        }
    }
}

/// The HTML of the horizontal line Insert horizontal line puts in, as a layout block.
/// It draws its own thin line, without margins, as the room around it comes from the
/// paragraphs it ends and starts: a layout block shows on the reader's page color.
const RULE_HTML: &str = "<hr style=\"border:0;border-top:1px solid #b4b4b4;margin:0\">";

/// A line starts with one tab for each step it's indented, before any list or quote marker.
pub(crate) const INDENT: char = '\t';
/// How far in Tab and Indent take a line, in steps.
pub(crate) const MAX_INDENT: usize = 8;
/// How far one step of indent takes a line in the HTML that goes out.
const INDENT_PX: usize = 40;

/// How many steps `line` is indented: the tabs it starts with, a byte each.
fn indent_of(line: &str) -> usize {
    line.bytes().take_while(|&byte| byte == b'\t').count()
}

/// The bytes a line's indent and its list or quote marker take, before what it says.
fn line_prefix_len(line: &str) -> usize {
    block_prefix_text(line).map_or_else(|| indent_of(line), |(_, bytes)| bytes)
}

/// The marker a line has after its indent, and the bytes both take. Prefix lengths are UTF-8
/// byte offsets into the borrowed line.
fn block_prefix_text(text: &str) -> Option<(BlockKind, usize)> {
    let indent = indent_of(text);
    let (kind, bytes) = marker_text(&text[indent..])?;
    Some((kind, indent + bytes))
}

fn marker_text(text: &str) -> Option<(BlockKind, usize)> {
    if text.starts_with("• ") {
        return Some((BlockKind::Bullet, "• ".len()));
    }
    if text.starts_with(QUOTE_MARKER) {
        return Some((BlockKind::Quote, QUOTE_MARKER.len()));
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && text.as_bytes().get(digits..digits + 2) == Some(b". ") {
        return Some((BlockKind::Number, digits + 2));
    }
    None
}

/// The number a numbered line shows, and where its digits are in it.
fn item_number(line: &str) -> Option<(u64, Range<usize>)> {
    let indent = indent_of(line);
    let (kind, bytes) = marker_text(&line[indent..])?;
    if kind != BlockKind::Number {
        return None;
    }
    let digits = indent..indent + bytes - 2;
    // A number too long to read continues as 2, as typed lists always have.
    Some((line[digits.clone()].parse().unwrap_or(1), digits))
}

/// Whether `line` is an item of a bulleted or numbered list.
fn is_list_line(line: &str) -> bool {
    matches!(
        block_prefix_text(line),
        Some((BlockKind::Bullet | BlockKind::Number, _))
    )
}

/// The numbers the numbered items of the list around `range` should show, where they show
/// others: each counts on from the item above it at its indent, in the same list, and the
/// first one of a nested list is 1. The first number of the list itself stays. Returns the
/// digits to replace, in order.
fn list_renumbering(text: &str, range: Range<usize>) -> Vec<(Range<usize>, String)> {
    let mut lines = Vec::new();
    let mut offset = 0;
    for line in text.split('\n') {
        lines.push((offset, line));
        offset += line.len() + 1;
    }
    let line_of = |byte: usize| {
        lines
            .partition_point(|(start, _)| *start <= byte)
            .saturating_sub(1)
    };
    let mut first = line_of(range.start);
    let mut last = line_of(range.end);
    while first > 0 && is_list_line(lines[first - 1].1) {
        first -= 1;
    }
    while last + 1 < lines.len() && is_list_line(lines[last + 1].1) {
        last += 1;
    }
    let mut counters: Vec<Option<u64>> = Vec::new();
    let mut changes = Vec::new();
    for &(start, line) in &lines[first..=last] {
        if !is_list_line(line) {
            counters.clear();
            continue;
        }
        let indent = indent_of(line);
        counters.truncate(indent + 1);
        counters.resize(indent + 1, None);
        match item_number(line) {
            Some((number, digits)) => {
                let wanted = match counters[indent] {
                    Some(previous) => previous.saturating_add(1),
                    None if indent == 0 => number,
                    None => 1,
                };
                if wanted != number {
                    changes.push((start + digits.start..start + digits.end, wanted.to_string()));
                }
                counters[indent] = Some(wanted);
            }
            None => counters[indent] = None,
        }
    }
    changes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineBlock {
    List { number: Option<u64> },
    Quote,
}

/// A list open in the HTML being written, with an item open in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OpenList {
    /// The number its next item shows, or none for bullets.
    next: Option<u64>,
    /// The list reserves room for markers on its own start edge.
    rtl: bool,
    /// Nested lists inherit the current item's direction.
    item_rtl: bool,
    /// They inherit the side it's aligned to as well.
    item_aligned: bool,
}

/// The lists, each nested in an item of the one before it, and the quote open in the HTML
/// being written.
#[derive(Default)]
struct OpenHtmlBlocks {
    lists: Vec<OpenList>,
    quote: bool,
}

impl OpenHtmlBlocks {
    /// Closes the lists nested deeper than `depth`.
    fn close_lists(&mut self, html: &mut String, depth: usize) {
        while self.lists.len() > depth {
            let list = self.lists.pop().expect("a list is open");
            html.push_str("</li>");
            html.push_str(if list.next.is_some() {
                "</ol>"
            } else {
                "</ul>"
            });
        }
    }

    fn close(&mut self, html: &mut String) {
        self.close_lists(html, 0);
        if std::mem::take(&mut self.quote) {
            html.push_str("</blockquote>");
        }
    }

    /// Opens an item `indent` steps in with the text `content`, numbered `number` or with a
    /// bullet, and the list it's in, nested in the item above it, once the item before it at
    /// that indent is closed. A list skipped over between them is opened with an item that
    /// shows no marker.
    fn list_item(
        &mut self,
        html: &mut String,
        indent: usize,
        number: Option<u64>,
        content: &str,
        paragraph: ParagraphStyle,
        purpose: HtmlPurpose,
    ) {
        if std::mem::take(&mut self.quote) {
            html.push_str("</blockquote>");
        }
        self.close_lists(html, indent + 1);
        if let Some(open) = self.lists.last()
            && self.lists.len() == indent + 1
        {
            if open.next.is_some() == number.is_some()
                && open.next.is_none_or(|next| Some(next) == number)
            {
                html.push_str("</li>");
            } else {
                self.close_lists(html, indent);
            }
        }
        // A list follows its first item when sending. Drafts leave automatic
        // direction editable on each item.
        let item_rtl = paragraph.direction.rtl(content);
        let rtl = purpose == HtmlPurpose::Outgoing && item_rtl;
        while self.lists.len() <= indent {
            let placeholder = self.lists.len() < indent;
            let parent = self.lists.last();
            let number = if placeholder { None } else { number };
            html.push_str(if number.is_some() { "<ol" } else { "<ul" });
            if let Some(start) = number.filter(|&n| n != 1) {
                use std::fmt::Write;
                write!(html, " start=\"{start}\"").expect("writing to a String cannot fail");
            }
            if rtl {
                html.push_str(r#" dir="rtl""#);
            } else if parent.is_some_and(|parent| parent.item_rtl) {
                html.push_str(match purpose {
                    HtmlPurpose::Editable => r#" dir="auto""#,
                    HtmlPurpose::Outgoing => r#" dir="ltr""#,
                });
            }
            // The nested items keep to their own side, as in the composer. A draft goes without
            // this, as it reads every nested list that way.
            if purpose == HtmlPurpose::Outgoing && parent.is_some_and(|parent| parent.item_aligned)
            {
                html.push_str(if rtl {
                    r#" style="text-align:right""#
                } else {
                    r#" style="text-align:left""#
                });
            }
            html.push('>');
            if placeholder {
                html.push_str("<li style=\"list-style-type:none\">");
            }
            self.lists.push(OpenList {
                next: None,
                rtl,
                item_rtl: rtl,
                item_aligned: false,
            });
        }
        let open = self.lists.last_mut().expect("an item has a list");
        open.next = number.map(|number| number.saturating_add(1));
        open.item_rtl = item_rtl;
        open.item_aligned = append_list_item_start(html, open.rtl, content, paragraph, purpose);
    }
}

/// A numbered line stays a paragraph when an HTML list would show another
/// number: one written with leading zeros, or past what lists count to.
fn html_line_block(line: &str) -> Option<(LineBlock, usize)> {
    let (kind, bytes) = block_prefix_text(line)?;
    let block = match kind {
        BlockKind::Bullet => LineBlock::List { number: None },
        BlockKind::Quote => LineBlock::Quote,
        BlockKind::Number => {
            let digits = &line[indent_of(line)..bytes - 2];
            if digits.len() > 1 && digits.starts_with('0') {
                return None;
            }
            let number = digits.parse::<i32>().ok()?;
            LineBlock::List {
                number: Some(u64::try_from(number).ok()?),
            }
        }
    };
    Some((block, bytes))
}

const HEADING_MARGIN_CSS: &str = "margin:0";

fn direction_text<'a>(
    text: &'a str,
    styles: &[ComposeStyleRun],
    range: Range<usize>,
) -> Cow<'a, str> {
    let first = styles.partition_point(|run| run.range.end <= range.start);
    let isolates = styles[first..]
        .iter()
        .take_while(move |run| run.range.start < range.end)
        .filter(|run| run.style.inline_direction.is_some())
        .map(|run| run.range.clone());
    paragraph::outside_isolates(text, range, isolates)
}

struct HtmlLine {
    paragraph: ParagraphStyle,
    purpose: HtmlPurpose,
    indent: usize,
    heading: u8,
}

/// Write physical alignment in both HTML and CSS for readers that drop one.
fn append_line_html(
    output: &mut String,
    text: &str,
    styles: &[ComposeStyleRun],
    range: Range<usize>,
    line: HtmlLine,
) {
    use std::fmt::Write;
    let HtmlLine {
        paragraph,
        purpose,
        indent,
        heading,
    } = line;
    let ParagraphStyle { align, direction } = paragraph;
    let visible = direction_text(text, styles, range.clone());
    let mut css = Vec::new();
    // A heading has no margins of its own, as a line of the composer has none.
    if heading > 0 {
        css.push(HEADING_MARGIN_CSS.to_owned());
    }
    if align != Alignment::Auto {
        css.push(format!("text-align:{}", align.name()));
    }
    if indent > 0 {
        let side = if direction.rtl(&visible) {
            "right"
        } else {
            "left"
        };
        css.push(format!("margin-{side}:{}px", indent * INDENT_PX));
    }
    let tag = match heading {
        1 => "h1",
        2 => "h2",
        3 => "h3",
        _ => "div",
    };
    output.push('<');
    output.push_str(tag);
    output.push_str(direction.html(&visible, purpose));
    if align != Alignment::Auto {
        let _ = write!(output, " align=\"{}\"", align.name());
    }
    if !css.is_empty() {
        let _ = write!(output, " style=\"{}\"", css.join(";"));
    }
    output.push('>');
    if range.is_empty() {
        output.push_str("<br>");
    } else {
        append_inline_html(output, text, styles, range, heading > 0);
    }
    output.push_str("</");
    output.push_str(tag);
    output.push('>');
}

/// An image as `<img>`, with its file in a `data:` URI, which goes out as an inline part. Its
/// size goes in its attributes and in CSS, as some readers take only one, and it shrinks to fit
/// narrower windows.
fn append_image_html(output: &mut String, image: &InlineImage) {
    use base64::Engine;
    use std::fmt::Write;
    if let Some(picture) = &image.on_the_web {
        append_web_picture_html(output, image, picture);
        return;
    }
    let (width, height) = image.shown_size();
    output.push_str("<img src=\"data:");
    output.push_str(image.mime_type);
    output.push_str(";base64,");
    base64::engine::general_purpose::STANDARD.encode_string(&image.data, output);
    output.push_str("\" alt=\"");
    for character in image.alt.chars() {
        append_html_char(output, character);
    }
    let _ = write!(
        output,
        "\" width=\"{width}\" height=\"{height}\" style=\"{}\">",
        image_css(width)
    );
}

/// A picture on the web as `<img>` with its address, at the size its HTML gave it or the one
/// chosen for it since.
fn append_web_picture_html(output: &mut String, image: &InlineImage, picture: &WebPicture) {
    use std::fmt::Write;
    for (start, value) in [
        ("<img src=\"", picture.src.as_str()),
        ("\" alt=\"", &image.alt),
    ] {
        output.push_str(start);
        for character in value.chars() {
            append_html_char(output, character);
        }
    }
    output.push('"');
    let width = image.shown_width.or(picture.width);
    if let Some(width) = width {
        let _ = write!(output, " width=\"{width}\"");
    }
    if picture.height.is_some() {
        let _ = write!(output, " height=\"{}\"", image.shown_size().1);
    }
    let css = width.map_or_else(|| FITTING_CSS.to_owned(), image_css);
    let _ = write!(output, " style=\"{css}\">");
}

/// The CSS for a picture whose own size nobody knows.
const FITTING_CSS: &str = "max-width:100%";

/// A layout block as it goes out: its HTML as it was kept, in a `<div>` that marks it, so a
/// draft reopens with it as a block again.
fn append_layout_html(output: &mut String, block: &LayoutBlock) {
    output.push_str("<div class=\"");
    output.push_str(flectar_mail_core::signatures::LAYOUT_CLASS);
    output.push_str("\">");
    output.push_str(&block.html);
    output.push_str("</div>");
}

/// The CSS for an image shown `width` pixels across.
fn image_css(width: u32) -> String {
    format!("width:{width}px;max-width:100%;height:auto")
}

const LEFT_MARKER_MARGIN: &str = ";margin-left:2.5em";
const RIGHT_MARKER_MARGIN: &str = ";margin-right:2.5em";

/// Returns whether the item names the side it's aligned to.
fn append_list_item_start(
    output: &mut String,
    list_rtl: bool,
    content: &str,
    paragraph: ParagraphStyle,
    purpose: HtmlPurpose,
) -> bool {
    let rtl = purpose == HtmlPurpose::Outgoing && paragraph.direction.rtl(content);
    output.push_str("<li");
    if list_rtl && !rtl {
        output.push_str(r#" dir="ltr""#);
    } else {
        output.push_str(paragraph.direction.html(content, purpose));
    }
    // A reversed item needs room for its marker on the opposite edge.
    // Readers can also inherit the list's physical alignment on <li>.
    let align = match (paragraph.align, list_rtl, rtl) {
        (Alignment::Auto, false, true) => Alignment::Right,
        (Alignment::Auto, true, false) => Alignment::Left,
        (align, _, _) => align,
    };
    if align != Alignment::Auto {
        output.push_str(" style=\"text-align:");
        output.push_str(align.name());
        if rtl != list_rtl {
            output.push_str(if rtl {
                RIGHT_MARKER_MARGIN
            } else {
                LEFT_MARKER_MARGIN
            });
        }
        output.push('"');
    }
    output.push('>');
    align != Alignment::Auto
}

/// The CSS for a run's color, highlight, size and font, if it has any: what goes in the
/// `style` of the span around it. Colors are `#rrggbb`, which every reader takes.
fn run_css(style: &CharacterStyle) -> Option<String> {
    let mut css = String::new();
    let mut declare = |property: &str, value: &str| {
        if !css.is_empty() {
            css.push(';');
        }
        css.push_str(property);
        css.push(':');
        css.push_str(value);
    };
    if let Some(color) = style.color {
        declare("color", &css_rgb(color));
    }
    if let Some(highlight) = style.highlight {
        declare("background-color", &css_rgb(highlight));
    }
    if let Some(size) = style.size.css() {
        declare("font-size", size);
    }
    if let Some(family) = style.family.css() {
        declare("font-family", &family);
    }
    (!css.is_empty()).then_some(css)
}

/// The HTML for the text in `range`. A heading's text takes the heading's size, and none
/// of its own.
fn append_inline_html(
    output: &mut String,
    text: &str,
    styles: &[ComposeStyleRun],
    range: Range<usize>,
    heading: bool,
) {
    let first = styles.partition_point(|run| run.range.end <= range.start);
    // HTML collapses repeated spaces and drops them at either end of a line,
    // so those spaces are written as no-break spaces.
    let mut after_space = true;
    let mut inline_direction = None;
    for run in styles[first..]
        .iter()
        .take_while(|run| run.range.start < range.end)
    {
        let start = run.range.start.max(range.start);
        let end = run.range.end.min(range.end);
        // Keep one isolate across changes of emphasis, font or link.
        if run.style.inline_direction != inline_direction {
            if inline_direction.is_some() {
                output.push_str("</span>");
            }
            inline_direction = run.style.inline_direction;
            if let Some(direction) = inline_direction {
                output.push_str("<span dir=\"");
                output.push_str(direction.name());
                output.push_str("\">");
            }
        }
        let sized;
        let style = if heading && run.style.size != TextSize::Normal {
            sized = CharacterStyle {
                size: TextSize::Normal,
                ..run.style.clone()
            };
            &sized
        } else {
            &run.style
        };
        append_html_run(output, text, start..end, range.end, style, &mut after_space);
    }
    if inline_direction.is_some() {
        output.push_str("</span>");
    }
}

fn append_html_run(
    output: &mut String,
    text: &str,
    range: Range<usize>,
    line_end: usize,
    style: &CharacterStyle,
    after_space: &mut bool,
) {
    if range.is_empty() {
        return;
    }
    // A layout block holds links of its own, so none goes around it.
    if let Some(block) = style.layout() {
        for character in text[range].chars() {
            if character == OBJECT_PLACEHOLDER {
                append_layout_html(output, block);
            } else {
                append_html_char(output, character);
            }
        }
        *after_space = false;
        return;
    }
    if let Some(url) = style.link.as_deref() {
        output.push_str("<a href=\"");
        for character in url.chars() {
            append_html_char(output, character);
        }
        output.push_str("\">");
    }
    if let Some(image) = style.image() {
        for character in text[range].chars() {
            if character == OBJECT_PLACEHOLDER {
                append_image_html(output, image);
            } else {
                append_html_char(output, character);
            }
        }
        if style.link.is_some() {
            output.push_str("</a>");
        }
        *after_space = false;
        return;
    }
    let css = run_css(style);
    if let Some(css) = &css {
        output.push_str("<span style=\"");
        crate::email_document::append_escaped(output, css);
        output.push_str("\">");
    }
    let tags = [
        (BOLD, "strong"),
        (ITALIC, "em"),
        (STRIKE, "s"),
        (UNDERLINE, "u"),
        (CODE, "code"),
    ];
    for (mark, tag) in tags {
        if style.marks & mark != 0 {
            output.push('<');
            output.push_str(tag);
            output.push('>');
        }
    }
    for (offset, character) in text[range.clone()].char_indices() {
        match character {
            ' ' if *after_space || range.start + offset + 1 == line_end => {
                output.push_str("&nbsp;");
            }
            '\t' => output.push_str("&nbsp;&nbsp;&nbsp;&nbsp;"),
            _ => append_html_char(output, character),
        }
        *after_space = matches!(character, ' ' | '\t');
    }
    for (mark, tag) in tags.into_iter().rev() {
        if style.marks & mark != 0 {
            output.push_str("</");
            output.push_str(tag);
            output.push('>');
        }
    }
    if css.is_some() {
        output.push_str("</span>");
    }
    if style.link.is_some() {
        output.push_str("</a>");
    }
}

fn append_html_char(output: &mut String, character: char) {
    match character {
        '&' => output.push_str("&amp;"),
        '<' => output.push_str("&lt;"),
        '>' => output.push_str("&gt;"),
        '"' => output.push_str("&quot;"),
        '\'' => output.push_str("&#39;"),
        _ => output.push(character),
    }
}

enum HtmlToken {
    Start {
        name: String,
        href: Option<String>,
        start: Option<String>,
        style: Option<String>,
        dir: Option<String>,
        align: Option<String>,
        src: Option<String>,
        alt: Option<Box<str>>,
        width: Option<Box<str>>,
        height: Option<Box<str>>,
    },
    End(String),
    Text(String),
    /// A layout block as `append_layout_html` writes it: the HTML in its `<div>`.
    Layout(String),
}

#[derive(Default)]
struct HtmlTokenSink {
    tokens: RefCell<Vec<HtmlToken>>,
    /// The layout block being read: how many `<div>`s deep in it, and its HTML so far.
    layout: RefCell<Option<(usize, String)>>,
}

impl HtmlTokenSink {
    /// Takes `token` into the layout block being read, if there is one. A block's HTML is
    /// written as it was, to be cleaned again as a block.
    fn read_layout(&self, token: &Token) -> bool {
        let mut layout = self.layout.borrow_mut();
        let Some((depth, html)) = layout.as_mut() else {
            return false;
        };
        match token {
            Token::TagToken(tag) if tag.kind == TagKind::StartTag => {
                if tag.name.as_str() == "div" {
                    *depth += 1;
                }
                crate::compose_paste::push_start_tag(
                    html,
                    tag.name.as_str(),
                    tag.attrs
                        .iter()
                        .map(|attribute| (attribute.name.local.as_str(), &*attribute.value)),
                );
            }
            Token::TagToken(tag) if tag.name.as_str() == "div" && *depth == 1 => {
                let html = std::mem::take(html);
                *layout = None;
                self.tokens.borrow_mut().push(HtmlToken::Layout(html));
            }
            Token::TagToken(tag) => {
                if tag.name.as_str() == "div" {
                    *depth -= 1;
                }
                html.push_str("</");
                html.push_str(tag.name.as_str());
                html.push('>');
            }
            Token::CharacterTokens(text) => crate::compose_paste::push_text(html, text),
            _ => {}
        }
        true
    }
}

impl TokenSink for HtmlTokenSink {
    type Handle = ();

    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        if self.read_layout(&token) {
            return TokenSinkResult::Continue;
        }
        let token = match token {
            Token::TagToken(tag) if tag.kind == TagKind::EndTag => {
                HtmlToken::End(tag.name.as_str().to_owned())
            }
            Token::TagToken(tag)
                if tag.name.as_str() == "div"
                    && tag.attrs.iter().any(|attribute| {
                        attribute.name.local.as_str() == "class"
                            && attribute
                                .value
                                .split_ascii_whitespace()
                                .any(|class| class == flectar_mail_core::signatures::LAYOUT_CLASS)
                    }) =>
            {
                *self.layout.borrow_mut() = Some((1, String::new()));
                return TokenSinkResult::Continue;
            }
            Token::TagToken(tag) => {
                let attribute = |wanted: &str| {
                    tag.attrs
                        .iter()
                        .find(|attribute| attribute.name.local.as_str() == wanted)
                        .map(|attribute| attribute.value.to_string())
                };
                HtmlToken::Start {
                    name: tag.name.as_str().to_owned(),
                    href: attribute("href"),
                    start: attribute("start"),
                    style: attribute("style"),
                    dir: attribute("dir"),
                    align: attribute("align"),
                    src: attribute("src"),
                    alt: attribute("alt").map(Into::into),
                    width: attribute("width").map(Into::into),
                    height: attribute("height").map(Into::into),
                }
            }
            Token::CharacterTokens(text) => HtmlToken::Text(text.to_string()),
            _ => return TokenSinkResult::Continue,
        };
        self.tokens.borrow_mut().push(token);
        TokenSinkResult::Continue
    }
}

const IMPORTED_MARKS: [u8; 5] = [BOLD, ITALIC, UNDERLINE, STRIKE, CODE];

fn imported_mark(tag: &str) -> Option<usize> {
    Some(match tag {
        "strong" | "b" => 0,
        "em" | "i" => 1,
        "u" => 2,
        "s" | "strike" | "del" => 3,
        "code" => 4,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct ImportedList {
    ordered: bool,
    next: u64,
}

/// Rebuilds editable text from the markup `body_html` writes. It also reads
/// drafts saved before quoted lines were grouped, and the copy a mail server
/// returns after sanitizing (an html/body wrapper, `rel` on links).
#[derive(Default)]
struct HtmlImport {
    text: String,
    styles: Vec<ComposeStyleRun>,
    marks: [u32; 5],
    links: Vec<Option<Arc<str>>>,
    /// The styles of the spans the text is in, innermost last.
    spans: Vec<SpanStyle>,
    lists: Vec<ImportedList>,
    in_item: bool,
    in_quote: bool,
    /// How many steps in the paragraph being read is.
    indent: usize,
    /// The heading level of the paragraph being read, and of each line read so far.
    heading: u8,
    line_open: bool,
    line_has_text: bool,
    pending_space: Option<CharacterStyle>,
    /// Block properties inherit until the matching end tag. Inline spans do
    /// not set the base direction of the surrounding paragraph.
    blocks: Vec<(String, HtmlParagraph)>,
    line_paragraphs: Vec<(HtmlParagraph, u8)>,
}

/// The direction, color, highlight, size and font a span gives the text in it.
#[derive(Clone, Default)]
struct SpanStyle {
    direction: Option<ParagraphDirection>,
    color: Option<Rgb>,
    highlight: Option<Rgb>,
    size: Option<TextSize>,
    family: Option<FontFamily>,
}

impl SpanStyle {
    /// The style `run_css` writes, or `None` for any other CSS.
    fn from_saved_css(css: &str) -> Option<Self> {
        let mut span = Self::default();
        for declaration in css.split(';').filter(|part| !part.trim().is_empty()) {
            let (property, value) = declaration.split_once(':')?;
            let value = value.trim();
            match property.trim() {
                "color" => span.color = Some(parse_rgb(value)?),
                "background-color" => span.highlight = Some(parse_rgb(value)?),
                "font-size" => span.size = Some(TextSize::from_css(value)?),
                "font-family" => span.family = Some(FontFamily::from_css(value)?),
                _ => return None,
            }
        }
        Some(span)
    }
}

/// Remove only the final indent declaration emitted by `append_line_html`.
/// All other declarations go through the paragraph CSS validator.
fn saved_indent(css: &str) -> Option<(&str, usize)> {
    // A server can write the declarations its own way, with spaces between
    // them or a semicolon after the last.
    let css = css.trim_end_matches(|c: char| c == ';' || c.is_ascii_whitespace());
    let (rest, last) = css.rsplit_once(';').unwrap_or(("", css));
    let Some(value) = last
        .split_once(':')
        .filter(|(name, _)| matches!(name.trim(), "margin-left" | "margin-right"))
        .map(|(_, value)| value.trim())
    else {
        return Some((css, 0));
    };
    let px = value.strip_suffix("px")?.parse::<usize>().ok()?;
    (px > 0 && px.is_multiple_of(INDENT_PX) && px / INDENT_PX <= MAX_INDENT)
        .then_some((rest, px / INDENT_PX))
}

struct ImportedBody {
    text: String,
    styles: Vec<ComposeStyleRun>,
    empty_paragraph: Option<ParagraphStyle>,
}

impl ImportedBody {
    /// Takes out the pictures on the web, apart from those whose address `keeps` takes.
    fn leave_out_web_pictures(&mut self, keeps: &dyn Fn(&str) -> bool) {
        let mut text = String::with_capacity(self.text.len());
        let mut styles = Vec::with_capacity(self.styles.len());
        let mut copied = 0;
        for mut run in std::mem::take(&mut self.styles) {
            text.push_str(&self.text[copied..run.range.start]);
            copied = run.range.end;
            let addresses = web_addresses(std::slice::from_ref(&run));
            if addresses.iter().any(|src| !keeps(src)) {
                // The rest of a table stays without them.
                let block = run.style.layout();
                let Some(block) = block.and_then(|block| LayoutBlock::new(&block.html)) else {
                    continue;
                };
                run.style.embed = Some(Embed::Layout(Arc::new(block)));
            }
            let start = text.len();
            text.push_str(&self.text[run.range]);
            styles.push(ComposeStyleRun {
                range: start..text.len(),
                style: run.style,
            });
        }
        text.push_str(&self.text[copied..]);
        self.text = text;
        self.styles = styles;
    }
}

impl HtmlImport {
    fn style(&self) -> CharacterStyle {
        let marks = IMPORTED_MARKS
            .into_iter()
            .zip(self.marks)
            .filter(|(_, depth)| *depth > 0)
            .fold(0, |marks, (mark, _)| marks | mark);
        let span = |value: fn(&SpanStyle) -> bool| self.spans.iter().rev().find(|span| value(span));
        CharacterStyle {
            marks,
            inline_direction: self.spans.iter().rev().find_map(|span| span.direction),
            link: self.links.last().cloned().flatten(),
            link_is_auto: false,
            color: span(|span| span.color.is_some()).and_then(|span| span.color),
            highlight: span(|span| span.highlight.is_some()).and_then(|span| span.highlight),
            size: span(|span| span.size.is_some())
                .and_then(|span| span.size)
                .unwrap_or_default(),
            family: span(|span| span.family.is_some())
                .and_then(|span| span.family.clone())
                .unwrap_or_default(),
            paragraph: ParagraphStyle::default(),
            embed: None,
            heading: 0,
        }
    }

    /// An image as `append_image_html` writes it.
    fn image(
        &mut self,
        src: &str,
        alt: Option<&str>,
        width: Option<&str>,
        height: Option<&str>,
        style: Option<&str>,
    ) -> Option<()> {
        let alt = alt.unwrap_or_default();
        let side = |side: &str| side.trim().parse::<u32>().ok().filter(|side| *side > 0);
        let width = match width {
            Some(width) => Some(side(width)?),
            None => None,
        };
        let on_the_web = InlineImage::on_the_web(src, alt, width, height.and_then(side));
        let image = if let Some(image) = on_the_web {
            let css = width.map_or_else(|| FITTING_CSS.to_owned(), image_css);
            if style.is_some_and(|style| style.trim() != css) {
                return None;
            }
            image
        } else {
            let mut image = InlineImage::from_data_uri(src, alt)?;
            let shown_width = width.unwrap_or(image.width);
            if style.is_some_and(|style| style.trim() != image_css(shown_width)) {
                return None;
            }
            image.shown_width = (shown_width != image.width).then_some(shown_width);
            image
        };
        if !self.line_open {
            self.start_line();
        }
        if let Some(space) = self.pending_space.take() {
            self.push(" ", space);
        }
        let style = CharacterStyle {
            embed: Some(Embed::Image(Arc::new(image))),
            ..self.style()
        };
        self.push(OBJECT_PLACEHOLDER.encode_utf8(&mut [0; 4]), style);
        self.line_has_text = true;
        Some(())
    }

    /// A layout block as `append_layout_html` writes it, cleaned again. One with nothing left
    /// to show leaves no place in the text.
    fn layout(&mut self, html: &str) {
        let Some(block) = LayoutBlock::of_draft(html) else {
            return;
        };
        if !self.line_open {
            self.start_line();
        }
        if let Some(space) = self.pending_space.take() {
            self.push(" ", space);
        }
        self.push(
            OBJECT_PLACEHOLDER.encode_utf8(&mut [0; 4]),
            layout_style(block),
        );
        self.line_has_text = true;
    }

    fn push(&mut self, text: &str, style: CharacterStyle) {
        let start = self.text.len();
        self.text.push_str(text);
        push_style_run(&mut self.styles, start..self.text.len(), style);
    }

    fn paragraph(&self) -> HtmlParagraph {
        self.blocks
            .last()
            .map(|(_, style)| *style)
            .unwrap_or_default()
    }

    fn start_line(&mut self) {
        if !self.line_paragraphs.is_empty() {
            self.push("\n", CharacterStyle::default());
        }
        self.line_paragraphs.push((self.paragraph(), self.heading));
        self.line_open = true;
        self.line_has_text = false;
        self.pending_space = None;
        if self.indent > 0 {
            let indent = INDENT.to_string().repeat(self.indent);
            self.push(&indent, CharacterStyle::default());
        }
        if self.in_quote {
            self.push(QUOTE_MARKER, CharacterStyle::default());
        }
    }

    fn end_line(&mut self) {
        self.line_open = false;
        self.pending_space = None;
    }

    fn characters(&mut self, text: &str) {
        for character in text.chars() {
            // Collapsible white space, as HTML renders it: one space between
            // words and none at either end of a line.
            if matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{c}') {
                if self.line_open && self.line_has_text && self.pending_space.is_none() {
                    self.pending_space = Some(self.style());
                }
                continue;
            }
            if !self.line_open {
                self.start_line();
            }
            if let Some(style) = self.pending_space.take() {
                self.push(" ", style);
            }
            let character = if character == '\u{a0}' {
                ' '
            } else {
                character
            };
            let style = self.style();
            self.push(character.encode_utf8(&mut [0; 4]), style);
            self.line_has_text = true;
        }
    }

    fn token(&mut self, token: HtmlToken) -> Option<()> {
        let block = |name: &str| {
            matches!(
                name,
                "html" | "body" | "div" | "h1" | "h2" | "h3" | "blockquote" | "ol" | "ul" | "li"
            )
        };
        match &token {
            HtmlToken::Start {
                name,
                dir,
                align,
                style,
                ..
            } if block(name) => {
                // Undo Send can reopen outgoing HTML. The marker margin is
                // derived from the list and gets recomputed on the next send.
                let css = match (name.as_str(), dir.as_deref(), style.as_deref()) {
                    ("li", Some("ltr"), Some(css)) => {
                        Some(css.strip_suffix(LEFT_MARKER_MARGIN).unwrap_or(css))
                    }
                    ("li", Some("rtl"), Some(css)) => {
                        Some(css.strip_suffix(RIGHT_MARKER_MARGIN).unwrap_or(css))
                    }
                    ("li", _, Some("list-style-type:none")) => None,
                    ("div" | "h1" | "h2" | "h3", _, css) => {
                        let css = if name == "div" {
                            css.unwrap_or_default()
                        } else {
                            let rest = css?.strip_prefix(HEADING_MARGIN_CSS)?;
                            if rest.is_empty() {
                                rest
                            } else {
                                rest.strip_prefix(';')?
                            }
                        };
                        let (css, indent) = saved_indent(css)?;
                        self.indent = indent;
                        Some(css)
                    }
                    (_, _, css) => css,
                };
                let mut paragraph =
                    self.paragraph()
                        .saved(dir.as_deref(), align.as_deref(), css)?;
                // The items of a nested list name what's chosen for them, and are automatic
                // otherwise, whatever the item above them is.
                if matches!(name.as_str(), "ul" | "ol") && self.in_item {
                    paragraph = HtmlParagraph::default();
                }
                self.blocks.push((name.clone(), paragraph));
            }
            HtmlToken::End(name) if block(name) => {
                if let Some(index) = self.blocks.iter().rposition(|(tag, _)| tag == name) {
                    self.blocks.truncate(index);
                }
            }
            _ => {}
        }
        match token {
            HtmlToken::Text(text) => self.characters(&text),
            HtmlToken::Layout(html) => self.layout(&html),
            HtmlToken::Start {
                name,
                src,
                alt,
                width,
                height,
                style,
                align,
                ..
            } if name == "img" => {
                if align.is_some() {
                    return None;
                }
                self.image(
                    &src?,
                    alt.as_deref(),
                    width.as_deref(),
                    height.as_deref(),
                    style.as_deref(),
                )?;
            }
            HtmlToken::Start {
                name, style, align, ..
            } if (style.is_some() || align.is_some()) && name != "span" && !block(&name) => {
                return None;
            }
            // The item that holds a list nested more than a step in the one around it.
            HtmlToken::Start {
                name, style, align, ..
            } if name == "li"
                && align.is_none()
                && style.as_deref() == Some("list-style-type:none") =>
            {
                self.lists.last()?;
                self.end_line();
                self.in_item = true;
            }
            HtmlToken::Start {
                name,
                href,
                start,
                style,
                align,
                dir,
                ..
            } => match name.as_str() {
                "html" | "head" | "body" | "meta" => {}
                "span" => {
                    let mut span = match style {
                        Some(css) => SpanStyle::from_saved_css(&css)?,
                        None => SpanStyle::default(),
                    };
                    span.direction = dir.as_deref().and_then(ParagraphDirection::from_attribute);
                    self.spans.push(span);
                }
                "div" if !self.in_item => {
                    self.end_line();
                }
                "div" if style.is_some() || align.is_some() => return None,
                // A heading, as `append_line_html` writes it.
                "h1" | "h2" | "h3" if !self.in_item && self.heading == 0 => {
                    self.end_line();
                    self.heading = name[1..].parse().ok()?;
                }
                "br" if !self.in_item => {
                    if !self.line_open {
                        self.start_line();
                    }
                    self.end_line();
                }
                // A list, or one nested in an item of the list around it.
                "ul" | "ol"
                    if !self.in_quote
                        && (self.lists.is_empty() || self.in_item)
                        && self.lists.len() <= MAX_INDENT =>
                {
                    self.end_line();
                    self.lists.push(ImportedList {
                        ordered: name == "ol",
                        next: start
                            .and_then(|start| start.trim().parse().ok())
                            .unwrap_or(1),
                    });
                    self.in_item = false;
                }
                "li" => {
                    let list = *self.lists.last()?;
                    if self.in_item {
                        return None;
                    }
                    self.end_line();
                    self.start_line();
                    let indent = INDENT.to_string().repeat(self.lists.len() - 1);
                    if list.ordered {
                        self.push(
                            &format!("{indent}{}. ", list.next),
                            CharacterStyle::default(),
                        );
                        if let Some(list) = self.lists.last_mut() {
                            list.next = list.next.saturating_add(1);
                        }
                    } else {
                        self.push(&format!("{indent}• "), CharacterStyle::default());
                    }
                    self.in_item = true;
                }
                "blockquote" if !self.in_quote && self.lists.is_empty() => {
                    self.end_line();
                    self.in_quote = true;
                }
                "a" => {
                    let link = href
                        .as_deref()
                        .map(str::trim)
                        .filter(|href| {
                            href.starts_with("https://")
                                || href.starts_with("http://")
                                || href.starts_with("mailto:")
                        })
                        .map(Arc::<str>::from);
                    self.links.push(link);
                }
                tag => self.marks[imported_mark(tag)?] += 1,
            },
            HtmlToken::End(name) => match name.as_str() {
                "html" | "head" | "body" | "meta" | "br" => {}
                "span" => {
                    self.spans.pop();
                }
                "div" | "h1" | "h2" | "h3" => {
                    self.end_line();
                    self.indent = 0;
                    self.heading = 0;
                }
                "li" => {
                    self.in_item = false;
                    self.end_line();
                }
                "ul" | "ol" => {
                    self.lists.pop();
                    // Back in the item that holds it, if it's nested.
                    self.in_item = !self.lists.is_empty();
                    self.end_line();
                }
                "blockquote" => {
                    self.in_quote = false;
                    self.end_line();
                }
                "a" => {
                    self.links.pop();
                }
                tag => {
                    let depth = &mut self.marks[imported_mark(tag)?];
                    *depth = depth.saturating_sub(1);
                }
            },
        }
        Some(())
    }

    fn finish(mut self) -> Option<ImportedBody> {
        if self.line_paragraphs.is_empty() {
            return None;
        }
        // A formatting run may cross a break. Walk both sets of boundaries
        // once, including each separator with the preceding paragraph.
        let mut start = 0;
        let mut first = 0;
        let mut empty_paragraph = None;
        let original = std::mem::take(&mut self.styles);
        for (source, heading) in self.line_paragraphs {
            let rest = &self.text[start..];
            let line = rest.split_once('\n').map_or(rest, |(line, _)| line);
            let paragraph = source.resolve(&direction_text(
                &self.text,
                &original,
                start..start + line.len(),
            ));
            if start == self.text.len() {
                empty_paragraph = Some(paragraph);
                break;
            }
            let end = (start + line.len() + 1).min(self.text.len());
            while let Some(run) = original.get(first).filter(|run| run.range.start < end) {
                let mut style = run.style.clone();
                style.paragraph = paragraph;
                style.heading = heading;
                push_style_run(
                    &mut self.styles,
                    run.range.start.max(start)..run.range.end.min(end),
                    style,
                );
                if run.range.end > end {
                    break;
                }
                first += 1;
            }
            start = end;
        }
        // A link written over its own address was found by `auto_link_urls`
        // where it would link that address again; anywhere else the user
        // set it by hand.
        let typed = typed_urls(&self.text).collect::<Vec<_>>();
        let mut index = 0;
        while let Some(run) = self.styles.get(index) {
            let Some(link) = run.style.link.clone() else {
                index += 1;
                continue;
            };
            let start = run.range.start;
            let end_index = index
                + self.styles[index..]
                    .iter()
                    .take_while(|run| run.style.link.as_ref() == Some(&link))
                    .count();
            let end = self.styles[end_index - 1].range.end;
            if typed.contains(&(start..end)) && self.text[start..end] == *link {
                for run in &mut self.styles[index..end_index] {
                    run.style.link_is_auto = true;
                }
            }
            index = end_index;
        }
        Some(ImportedBody {
            text: self.text,
            styles: self.styles,
            empty_paragraph,
        })
    }
}

/// A signature's text and formatting, without the blank space around it: the composer's own
/// HTML as it wrote it, other HTML that lays its text out in a table or with rules as one
/// layout block that keeps it, and the rest with the formatting pasting keeps. `None` when it
/// holds no text.
fn signature_runs(html: &str, base: &CharacterStyle) -> Option<(String, Vec<ComposeStyleRun>)> {
    import_body_html(html)
        .map(|mut body| {
            body.leave_out_web_pictures(&|_| false);
            (body.text, body.styles)
        })
        .or_else(|| {
            crate::compose_paste::layout_html(html)
                .and_then(|layout| LayoutBlock::new(&layout))
                .map(layout_runs)
        })
        .or_else(|| crate::compose_paste::styled_text(html, base))
        .map(|(text, runs)| trimmed_runs(text, runs))
        .filter(|(text, _)| !text.is_empty())
}

/// Whether characters in these styles link to the same address, and hold the same picture or
/// layout block.
fn same_content(one: Option<&CharacterStyle>, other: Option<&CharacterStyle>) -> bool {
    let link = |style: Option<&CharacterStyle>| style.and_then(|style| style.link.clone());
    let embed = |style: Option<&CharacterStyle>| style.and_then(|style| style.embed.clone());
    link(one) == link(other)
        && match (embed(one), embed(other)) {
            (None, None) => true,
            (Some(Embed::Image(one)), Some(Embed::Image(other))) => {
                one.data == other.data && one.on_the_web == other.on_the_web
            }
            (Some(Embed::Layout(one)), Some(Embed::Layout(other))) => one.reads_as(&other),
            _ => false,
        }
}

/// Whether a signature's `text` has a `-- ` line, or the dashes without their space.
pub(crate) fn has_separator_line(text: &str) -> bool {
    text.lines().any(|line| line.trim_end() == "--")
}

/// `text`, styled by `runs`, with each image in its place as its description, or as its alt
/// text alone when `described` is false, and each layout block as its text.
fn objects_as_text(text: &str, runs: &[ComposeStyleRun], described: bool) -> String {
    let mut shown_text = String::with_capacity(text.len());
    let mut copied = 0;
    for (offset, _) in text.match_indices(OBJECT_PLACEHOLDER) {
        let shown = match style_at_runs(runs, offset).and_then(|style| style.embed.as_ref()) {
            Some(Embed::Image(image)) if described => image.description(),
            Some(Embed::Image(image)) => image.alt.trim().to_owned(),
            Some(Embed::Layout(block)) => block.plain_text(described),
            None => continue,
        };
        shown_text.push_str(&text[copied..offset]);
        shown_text.push_str(&shown);
        copied = offset + OBJECT_PLACEHOLDER.len_utf8();
    }
    shown_text.push_str(&text[copied..]);
    shown_text
}

/// The style of an object placeholder that holds `block`.
fn layout_style(block: LayoutBlock) -> CharacterStyle {
    CharacterStyle {
        embed: Some(Embed::Layout(Arc::new(block))),
        ..CharacterStyle::default()
    }
}

/// `block` as text: the placeholder that holds it.
fn layout_runs(block: LayoutBlock) -> (String, Vec<ComposeStyleRun>) {
    let text = OBJECT_PLACEHOLDER.to_string();
    let runs = vec![ComposeStyleRun {
        range: 0..text.len(),
        style: layout_style(block),
    }];
    (text, runs)
}

/// Whether text in `style` reads the same as plain text in `base`: no marks, colors, other
/// fonts, alignment, pictures, or links but those typed as addresses.
fn is_plain_style(style: &CharacterStyle, base: &CharacterStyle) -> bool {
    style.marks == 0
        && style.color.is_none()
        && style.highlight.is_none()
        && style.size == base.size
        && style.family == base.family
        && style.paragraph == ParagraphStyle::default()
        && style.heading == 0
        && style.embed.is_none()
        && (style.link.is_none() || style.link_is_auto)
}

/// `text`, styled by `runs`, as plain text: each link followed by its address in angle brackets
/// where its text doesn't show it, as mail apps write links in plain text, and each picture as
/// its description, or as its alt text alone when `described` is false. Also where `offset` in
/// `text` lands in it.
fn plain_text_of(
    text: &str,
    runs: &[ComposeStyleRun],
    described: bool,
    offset: usize,
) -> (String, usize) {
    let mut plain = String::with_capacity(text.len());
    let mut mapped = None;
    let mut copy = |plain: &mut String, range: Range<usize>| {
        if mapped.is_none() && (range.start..=range.end).contains(&offset) {
            mapped = Some(plain.len() + offset - range.start);
        }
        plain.push_str(&text[range]);
    };
    let mut at = 0;
    // Where the link being written started in `text`.
    let mut link_start = 0;
    for (index, run) in runs.iter().enumerate() {
        let range = run.range.start.max(at)..run.range.end.min(text.len());
        if range.start > at {
            copy(&mut plain, at..range.start);
        }
        if range.is_empty() {
            continue;
        }
        let continues_link = index > 0
            && runs[index - 1].range.end == range.start
            && runs[index - 1].style.link.is_some()
            && runs[index - 1].style.link == run.style.link;
        if !continues_link {
            link_start = range.start;
        }
        match &run.style.embed {
            Some(embed) => {
                for (local, character) in text[range.clone()].char_indices() {
                    if character == OBJECT_PLACEHOLDER {
                        copy(&mut plain, range.start + local..range.start + local);
                        match embed {
                            Embed::Image(image) if described => {
                                plain.push_str(&image.description());
                            }
                            Embed::Image(image) => plain.push_str(image.alt.trim()),
                            Embed::Layout(block) => plain.push_str(&block.plain_text(described)),
                        }
                    } else {
                        let start = range.start + local;
                        copy(&mut plain, start..start + character.len_utf8());
                    }
                }
            }
            None => copy(&mut plain, range.clone()),
        }
        at = range.end;
        // A link's address follows its last run.
        if let Some(url) = &run.style.link {
            let ends_link = runs.get(index + 1).is_none_or(|next| {
                next.range.start != range.end || next.style.link.as_ref() != Some(url)
            });
            if ends_link && !shows_address(&text[link_start..range.end], url) {
                plain.push_str(" <");
                plain.push_str(url);
                plain.push('>');
            }
        }
    }
    if at < text.len() {
        copy(&mut plain, at..text.len());
    }
    let mapped = mapped.unwrap_or(plain.len());
    (plain, mapped)
}

/// Whether a link's `text` already shows its `address`, as a typed address does.
fn shows_address(text: &str, address: &str) -> bool {
    fn bare(value: &str) -> &str {
        let value = value.trim();
        let value = ["mailto:", "https://", "http://"]
            .iter()
            .find_map(|scheme| {
                value
                    .get(..scheme.len())
                    .filter(|start| start.eq_ignore_ascii_case(scheme))
                    .map(|_| &value[scheme.len()..])
            })
            .unwrap_or(value);
        value.strip_suffix('/').unwrap_or(value)
    }
    bare(text).eq_ignore_ascii_case(bare(address))
}

/// What a signature's HTML reads as, pictures named in their places, for its preview.
pub(crate) fn signature_preview(html: &str) -> String {
    let mut document = RichComposeDocument::default();
    document.load_signature_html(html);
    document.text_with_image_descriptions()
}

/// `text` without the blank space around it, and `runs` cut to what's left.
fn trimmed_runs(text: String, runs: Vec<ComposeStyleRun>) -> (String, Vec<ComposeStyleRun>) {
    let start = text.len() - text.trim_start().len();
    let end = text.trim_end().len().max(start);
    let runs = runs
        .into_iter()
        .filter_map(|run| {
            let range =
                run.range.start.clamp(start, end) - start..run.range.end.clamp(start, end) - start;
            (!range.is_empty()).then_some(ComposeStyleRun {
                range,
                style: run.style,
            })
        })
        .collect();
    (text[start..end].to_owned(), runs)
}

/// The addresses of the pictures on the web in `styles`, those in layout blocks too.
fn web_addresses(styles: &[ComposeStyleRun]) -> Vec<Arc<str>> {
    let mut addresses = Vec::new();
    for style in styles.iter().map(|run| &run.style) {
        if let Some(picture) = style.image().and_then(|image| image.on_the_web.as_deref()) {
            addresses.push(picture.src.as_str().into());
        }
        if let Some(block) = style.layout() {
            crate::compose_paste::with_picture_sources(&block.html, |src| {
                addresses.extend(crate::compose_paste::web_picture(src).map(Arc::from));
                None
            });
        }
    }
    addresses
}

/// What reading HTML does with the pictures on the web in it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WebPictures {
    /// They keep their place and address, and are never loaded: in a draft.
    Kept,
    LeftOut,
}

/// The plain text of a draft's quote, whose lines are `text` in `runs`.
pub(crate) fn quoted_plain_text(text: &str, runs: &[ComposeStyleRun]) -> String {
    with_plain_text_quotes(&plain_text_of(text, runs, true, 0).0)
}

fn import_body_html(html: &str) -> Option<ImportedBody> {
    let tokenizer = Tokenizer::new(HtmlTokenSink::default(), Default::default());
    let input = BufferQueue::default();
    input.push_back(html.into());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    let mut import = HtmlImport::default();
    for token in tokenizer.sink.tokens.into_inner() {
        import.token(token)?;
    }
    import.finish()
}

/// Where `text` holds web addresses that link themselves: whole words that
/// start with http:// or https://, less the punctuation that follows them.
fn typed_urls(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut next = 0;
    std::iter::from_fn(move || {
        while next < text.len() {
            let start = next + text[next..].find(|character: char| !character.is_whitespace())?;
            let end = text[start..]
                .find(char::is_whitespace)
                .map_or(text.len(), |relative| start + relative);
            next = end;
            let token =
                text[start..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}']);
            if token.starts_with("https://") || token.starts_with("http://") {
                return Some(start..start + token.len());
            }
        }
        None
    })
}

/// A saved reply can have a separate quote after the imported body.
fn matches_draft_text(expected: &str, imported: &str, whole: bool) -> bool {
    expected
        .strip_prefix(imported)
        .is_some_and(|rest| rest.is_empty() || !whole && rest.starts_with('\n'))
}

/// How far the outgoing plain-text part matches the imported body. A message taken
/// back with Undo, or one that couldn't be sent, stays a draft as it was
/// sent: its plain text writes out each link's address, names each picture,
/// reads a layout block as its text and turns quote blocks into plain-text
/// quotes, so it isn't the text its HTML imports as. When it is what sending
/// writes from that HTML, word for word, the two hold the same message, and
/// the HTML reopens as it is. The same differences match as in
/// [`saved_styles`], and with a layout block any in white space: versions
/// differ in how they part the text of its cells.
fn sent_document(body: &ImportedBody, text: &str, whole: bool) -> Option<usize> {
    let sent = with_plain_text_quotes(&plain_text_of(&body.text, &body.styles, true, 0).0);
    if body.styles.iter().any(|run| run.style.layout().is_some()) {
        return after_words(text, &sent, whole);
    }
    [Indents::Kept, Indents::Spaced]
        .into_iter()
        .find_map(|indents| {
            let (sent, _) = text_as_html_reads_it(&sent, indents);
            let (expected, offsets) = text_as_html_reads_it(text, indents);
            let (sent_kept, _, _) = without_line_end_spaces(&sent);
            let (expected_kept, _, expected_from) = without_line_end_spaces(&expected);
            if !matches_draft_text(&expected_kept, &sent_kept, whole) {
                return None;
            }
            Some(offsets[expected_from[sent_kept.len()]])
        })
}

/// Where `text` goes on after `words`, whatever white space is between them:
/// at its end, or before a line break when `whole` is false. It may lack the
/// marks of a quote's blank lines.
fn after_words(text: &str, words: &str, whole: bool) -> Option<usize> {
    let mut rest = text;
    for word in words.split_whitespace() {
        let next = rest.trim_start();
        let (next, after) = next.split_at(next.find(char::is_whitespace).unwrap_or(next.len()));
        if next == word {
            rest = after;
        } else if word != ">" {
            return None;
        }
    }
    rest = rest.trim_start_matches([' ', '\t']);
    let ends = rest.trim().is_empty() || !whole && rest.starts_with(['\r', '\n']);
    ends.then(|| text.len() - rest.len())
}

/// How [`text_as_html_reads_it`] reads the tabs a line starts with.
#[derive(Clone, Copy)]
enum Indents {
    /// As the indent the HTML keeps them as.
    Kept,
    /// As four spaces each, as HTML written before indents were kept reads them: a draft saved
    /// then with a line starting with a tab, as pasted text has, still reopens with its
    /// formatting.
    Spaced,
}

/// Match the draft text or the part before a quote. Only after a match,
/// map the HTML styles to the original bytes. HTML keeps tabs as spaces, a
/// no-break space as a plain one and a CRLF line end as LF, so those
/// differences still match, as do spaces that end a line: text sent as
/// format=flowed comes back without them (RFC 3676 section 4.2). Any other
/// difference means the HTML belongs to other text.
fn saved_styles(body: &mut ImportedBody, text: &str, whole: bool) -> Option<usize> {
    [Indents::Kept, Indents::Spaced]
        .into_iter()
        .find_map(|indents| {
            let (expected, offsets) = text_as_html_reads_it(text, indents);
            // Keep exact positions when possible. A line of spaces can be the
            // only run holding its paragraph's formatting.
            let flowed = if matches_draft_text(&expected, &body.text, whole) {
                None
            } else {
                let (imported_kept, imported_at, _) = without_line_end_spaces(&body.text);
                let (expected_kept, _, expected_from) = without_line_end_spaces(&expected);
                if !matches_draft_text(&expected_kept, &imported_kept, whole) {
                    return None;
                }
                Some((imported_at, expected_from))
            };
            let in_text = |byte: usize| {
                let expected_byte = flowed.as_ref().map_or(byte, |(at, from)| from[at[byte]]);
                offsets[expected_byte]
            };
            body.styles.retain_mut(|run| {
                run.range = in_text(run.range.start)..in_text(run.range.end);
                !run.range.is_empty()
            });
            Some(in_text(body.text.len()))
        })
}

/// `text`, with `styles` on it, where each line that is a quote marker
/// without its space gets the space back. That is how an empty line of a
/// quote block comes back from text sent as format=flowed, which drops the
/// spaces that end its lines (RFC 3676 section 4.2).
fn with_whole_quote_markers(
    text: &str,
    mut styles: Vec<ComposeStyleRun>,
) -> (String, Vec<ComposeStyleRun>) {
    let bare = QUOTE_MARKER.trim_end();
    let mut spaces = Vec::new();
    for (line, _) in paragraph::lines(text) {
        if &text[line.clone()] == bare {
            spaces.push(line.end);
        }
    }
    if spaces.is_empty() {
        return (text.to_owned(), styles);
    }
    let mut restored = String::with_capacity(text.len() + spaces.len());
    let mut copied = 0;
    for &space in &spaces {
        restored.push_str(&text[copied..space]);
        restored.push(' ');
        copied = space;
    }
    restored.push_str(&text[copied..]);
    // A run that starts where a space goes starts after it; one that ends
    // there ends before it.
    let moved = |offset: usize, start: bool| {
        offset
            + spaces
                .iter()
                .filter(|&&space| space < offset || start && space == offset)
                .count()
    };
    for run in &mut styles {
        run.range = moved(run.range.start, true)..moved(run.range.end, false);
    }
    (restored, styles)
}

/// `text` without the spaces that end its lines, with where each byte of
/// `text` lands in it, and where each byte of it comes from in `text`, each
/// plus one for the end. A dropped space lands where the next byte kept does.
fn without_line_end_spaces(text: &str) -> (String, Vec<usize>, Vec<usize>) {
    let mut kept = String::with_capacity(text.len());
    let mut at = Vec::with_capacity(text.len() + 1);
    let mut from = Vec::with_capacity(text.len() + 1);
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        let trimmed = content.trim_end_matches(' ');
        for index in 0..trimmed.len() {
            at.push(kept.len() + index);
            from.push(offset + index);
        }
        kept.push_str(trimmed);
        at.resize(offset + content.len(), kept.len());
        if line.ends_with('\n') {
            at.push(kept.len());
            from.push(offset + content.len());
            kept.push('\n');
        }
        offset += line.len();
    }
    at.push(kept.len());
    from.push(text.len());
    (kept, at, from)
}

/// `text` as its HTML imports back, reading the tabs lines start with as `indents` says, with
/// the byte offset in `text` where each byte of the result comes from, plus one for the end.
fn text_as_html_reads_it(text: &str, indents: Indents) -> (String, Vec<usize>) {
    let mut read = String::with_capacity(text.len());
    let mut offsets = Vec::with_capacity(text.len() + 1);
    let mut characters = text.char_indices().peekable();
    // The tabs a line starts with are its indent, which the HTML keeps as such, as far in as
    // it goes.
    let mut line_start = true;
    let mut steps = 0;
    while let Some((offset, character)) = characters.next() {
        let indent = character == '\t' && line_start && matches!(indents, Indents::Kept);
        // A CR only ends a line before an LF, which goes with it.
        line_start = indent || matches!(character, '\n' | '\r');
        steps = if indent { steps + 1 } else { 0 };
        match character {
            '\t' if indent && steps > MAX_INDENT => {}
            '\t' if indent => read.push('\t'),
            '\t' => read.push_str("    "),
            '\u{a0}' => read.push(' '),
            // The LF of a CRLF stands at the CR, so formatting that ends
            // with the line leaves the CR out.
            '\r' if matches!(characters.peek(), Some((_, '\n'))) => {
                characters.next();
                read.push('\n');
            }
            other if paragraph::is_break(other) => read.push('\n'),
            other => read.push(other),
        }
        offsets.resize(read.len(), offset);
    }
    offsets.push(text.len());
    (read, offsets)
}

fn ordered(a: usize, b: usize) -> (usize, usize) {
    if a <= b { (a, b) } else { (b, a) }
}

fn to_i32(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// Whether `character` is a line break that ends a line wherever it is: one Unicode makes
/// mandatory (VT, FF, NEL, LS and PS), which CSS breaks a line at whatever the white space
/// style, or a separator from U+001C to U+001E, which starts a paragraph as PS does.
pub(crate) fn is_forced_line_break(character: char) -> bool {
    matches!(
        character,
        '\u{b}' | '\u{c}' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// Whether `character` ends a line other than as LF, the only line break the text holds: a
/// CR, also before an LF, as text from Windows ends its lines, or a forced line break. In text
/// that isn't plain ASCII, cosmic-text starts a paragraph at a CR, NEL, PS or separator, where
/// the editor counts no line.
fn is_other_line_break(character: char) -> bool {
    character == '\r' || is_forced_line_break(character)
}

/// `text` with LF for each line break, as the composer's text has them: one for a CRLF, and
/// one for each other line break [`is_other_line_break`] lists.
fn with_lf_line_breaks(text: &str) -> Cow<'_, str> {
    with_lf_line_breaks_at(text, &mut [])
}

/// [`with_lf_line_breaks`], with each of `offsets` in `text` moved to the same place in the
/// result. One inside a CRLF goes before its LF, at the end of the line the CRLF ends.
fn with_lf_line_breaks_at<'a>(text: &'a str, offsets: &mut [usize]) -> Cow<'a, str> {
    if !text.contains(is_other_line_break) {
        return Cow::Borrowed(text);
    }
    let mut written = String::with_capacity(text.len());
    // Where each line break that changes starts and ends, and the bytes taken out up to its end.
    let mut breaks: Vec<(usize, usize, usize)> = Vec::new();
    let mut removed = 0;
    let mut copied = 0;
    let mut characters = text.char_indices().peekable();
    while let Some((start, character)) = characters.next() {
        if !is_other_line_break(character) {
            continue;
        }
        let mut end = start + character.len_utf8();
        if character == '\r' && characters.next_if(|&(_, next)| next == '\n').is_some() {
            end += 1;
        }
        written.push_str(&text[copied..start]);
        written.push('\n');
        copied = end;
        removed += end - start - 1;
        breaks.push((start, end, removed));
    }
    written.push_str(&text[copied..]);
    for offset in offsets {
        let before = breaks.partition_point(|&(start, _, _)| start < *offset);
        if let Some(&(_, end, removed_by_end)) = before.checked_sub(1).map(|index| &breaks[index]) {
            *offset = if *offset < end {
                end - 1 - removed_by_end
            } else {
                *offset - removed_by_end
            };
        }
    }
    Cow::Owned(written)
}

/// `text`, styled by `runs`, with [`with_lf_line_breaks`]'s line breaks, and the runs and each
/// of `offsets` moved along. `None` when it has no other line breaks. A run that held only the
/// CR of a CRLF goes.
fn with_lf_line_breaks_styled(
    text: &str,
    runs: &[ComposeStyleRun],
    offsets: &mut [usize],
) -> Option<(String, Vec<ComposeStyleRun>)> {
    if !text.contains(is_other_line_break) {
        return None;
    }
    let mut moved: Vec<usize> = runs
        .iter()
        .flat_map(|run| [run.range.start, run.range.end])
        .chain(offsets.iter().copied())
        .collect();
    let text = with_lf_line_breaks_at(text, &mut moved).into_owned();
    let (bounds, moved_offsets) = moved.split_at(runs.len() * 2);
    offsets.copy_from_slice(moved_offsets);
    let runs = runs
        .iter()
        .zip(bounds.as_chunks::<2>().0)
        .filter(|(_, [start, end])| start < end)
        .map(|(run, &[start, end])| ComposeStyleRun {
            range: start..end,
            style: run.style.clone(),
        })
        .collect();
    Some((text, runs))
}

#[cfg(test)]
#[path = "rich_compose/outgoing_tests.rs"]
mod outgoing_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn loaded_text_is_where_undo_stops() {
        let mut document = RichComposeDocument::default();
        document.load("Quoted reply", 0, 0);
        assert_eq!(document.history("undo"), None);
        assert_eq!(document.text(), "Quoted reply");
        document.synchronize_key_edit("Hi\nQuoted reply", 3, 3, "\n");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "Quoted reply");
        assert_eq!(document.history("undo"), None);
    }

    use super::*;

    fn assert_style_coverage(document: &RichComposeDocument) {
        let mut end = 0;
        for run in &document.styles {
            assert_eq!(run.range.start, end);
            assert!(run.range.end > run.range.start);
            assert!(document.text.is_char_boundary(run.range.start));
            assert!(document.text.is_char_boundary(run.range.end));
            end = run.range.end;
        }
        assert_eq!(end, document.text.len());
        assert!(
            document
                .styles
                .windows(2)
                .all(|pair| pair[0].style != pair[1].style)
        );
    }

    fn assert_fixture_state(
        document: &RichComposeDocument,
        text: &str,
        html: &str,
        selection: (i32, i32),
        runs: &[(Range<usize>, u8, Option<&str>)],
    ) {
        assert_eq!(document.text(), text);
        assert_eq!(document.body_html().as_deref(), Some(html));
        assert_eq!(document.selection, selection);
        assert_eq!(document.styles.len(), runs.len());
        for (actual, expected) in document.styles.iter().zip(runs) {
            assert_eq!(actual.range, expected.0);
            assert_eq!(actual.style.marks, expected.1);
            assert_eq!(actual.style.link.as_deref(), expected.2);
        }
        assert_style_coverage(document);
    }

    #[test]
    fn html_export_preserves_all_marks_and_escaped_unicode() {
        let text = "<&\"'é👩‍🚀>";
        let mut document = RichComposeDocument::default();
        document.synchronize(text, 0, text.len() as i32);
        for mark in ["bold", "italic", "underline", "strike", "code"] {
            document.format(mark, text, 0, text.len() as i32);
        }
        document.set_link("https://example.org/?a=\"&b='", text, 0, text.len() as i32);
        assert_eq!(
            document.body_html().unwrap(),
            "<div><a href=\"https://example.org/?a=&quot;&amp;b=&#39;\"><strong><em><s><u><code>&lt;&amp;&quot;&#39;é👩‍🚀&gt;</code></u></s></em></strong></a></div>"
        );
    }

    #[test]
    fn normalizing_styles_reuses_vector_storage() {
        let mut document = RichComposeDocument {
            text: "é界xy".into(),
            styles: Vec::with_capacity(20),
            ..RichComposeDocument::default()
        };
        for range in [0..2, 2..5, 5..6, 6..7] {
            document.styles.push(ComposeStyleRun {
                range,
                style: CharacterStyle::default(),
            });
        }
        let pointer = document.styles.as_ptr();
        let capacity = document.styles.capacity();
        document.merge_styles();
        assert_eq!(document.styles.as_ptr(), pointer);
        assert_eq!(document.styles.capacity(), capacity);
        assert_eq!(document.styles.len(), 1);
        assert_eq!(document.styles[0].range, 0..7);
        assert_style_coverage(&document);
    }

    #[test]
    fn selected_style_fragment_allocates_only_intersecting_runs() {
        let styles = (0..1000)
            .map(|byte| ComposeStyleRun {
                range: byte..byte + 1,
                style: CharacterStyle {
                    marks: if byte % 2 == 0 { BOLD } else { ITALIC },
                    ..Default::default()
                },
            })
            .collect::<Vec<_>>();
        let fragment = style_fragment(&styles, 900..903);
        assert_eq!(fragment.len(), 3);
        assert_eq!(fragment.capacity(), 3);
        assert_eq!(fragment[0].range, 0..1);
        assert_eq!(fragment[2].range, 2..3);
        assert!(style_fragment(&styles, 900..900).is_empty());
    }

    #[test]
    fn replacing_fragmented_styles_does_not_retain_removed_capacity() {
        let old = (0..1000)
            .map(|byte| ComposeStyleRun {
                range: byte..byte + 1,
                style: CharacterStyle {
                    marks: if byte % 2 == 0 { BOLD } else { ITALIC },
                    ..Default::default()
                },
            })
            .collect::<Vec<_>>();
        let inserted = [ComposeStyleRun {
            range: 0..1,
            style: CharacterStyle::default(),
        }];
        let result = replaced_style_runs(&old, 0, 1000, &inserted);
        assert_eq!(result.len(), 1);
        assert_eq!(result.capacity(), 1);
        assert_eq!(result[0].range, 0..1);
        let empty = replaced_style_runs(&old, 0, 1000, &[]);
        assert_eq!(empty.capacity(), 0);
    }

    #[test]
    fn inline_formatting_never_changes_editable_text() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Hello world", 0, 5);
        let selection = document.format("bold", "Hello world", 0, 5);
        assert_eq!(document.text(), "Hello world");
        assert_eq!(selection, ComposeSelection { start: 0, end: 5 });
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div><strong>Hello</strong> world</div>")
        );
        assert!(document.active_marks().bold);
    }

    #[test]
    fn typing_inside_a_mark_inherits_that_mark() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Hello", 0, 5);
        document.format("italic", "Hello", 0, 5);
        document.update_selection(5, 5);
        document.synchronize("Hello!", 6, 6);
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div><em>Hello!</em></div>")
        );
    }

    #[test]
    fn inserted_template_replaces_the_selection_and_can_be_undone() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Hello placeholder", 6, 17);
        let selection = document.insert_text("there");
        assert_eq!(document.text(), "Hello there");
        assert_eq!(selection, ComposeSelection { start: 11, end: 11 });

        document.history("undo");
        assert_eq!(document.text(), "Hello placeholder");
    }

    #[test]
    fn collapsed_toolbar_mark_survives_the_focus_selection_callback() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Hello ", 6, 6);
        document.format("bold", "Hello ", 6, 6);
        document.update_selection(6, 6);
        document.synchronize("Hello W", 7, 7);

        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>Hello <strong>W</strong></div>")
        );
    }

    #[test]
    fn long_unicode_block_edits_keep_compact_styles_and_undo() {
        let text = format!("{}\nsecond é👩‍🚀\n", "界".repeat(350_000));
        let start = text.find("second").unwrap() as i32;
        let end = (text.len() - 1) as i32;
        let mut document = RichComposeDocument::default();
        document.synchronize(&text, start, end);
        document.format("bold", &text, start, end);
        let html_before = document.body_html();
        document.format("bullet", &text, start, end);
        assert!(document.text().contains("\n• second é👩‍🚀\n"));
        assert!(document.style_runs().len() <= 5);
        assert!(
            document
                .body_html()
                .unwrap()
                .contains("<li><strong>second é👩‍🚀</strong></li>")
        );
        document.history("undo").unwrap();
        assert_eq!(document.text(), text);
        assert_eq!(document.body_html(), html_before);
        document.history("redo").unwrap();
        assert!(document.text().contains("\n• second é👩‍🚀\n"));
        assert_style_coverage(&document);
    }

    #[test]
    fn block_controls_create_semantic_email_html() {
        let mut document = RichComposeDocument::default();
        document.synchronize("One\nTwo", 0, 7);
        document.format("bullet", "One\nTwo", 0, 7);
        assert_eq!(document.text(), "• One\n• Two");
        assert_eq!(
            document.body_html().as_deref(),
            Some("<ul><li>One</li><li>Two</li></ul>")
        );
    }

    #[test]
    fn enter_continues_bulleted_and_numbered_lists() {
        let mut document = RichComposeDocument::default();
        document.synchronize("• First", 9, 9);
        let bullet = document.synchronize("• First\n", 10, 10);
        assert_eq!(document.text(), "• First\n• ");
        assert_eq!(bullet, ComposeSelection { start: 14, end: 14 });

        document.reset();
        document.synchronize("3. Third", 8, 8);
        let numbered = document.synchronize("3. Third\n", 9, 9);
        assert_eq!(document.text(), "3. Third\n4. ");
        assert_eq!(numbered, ComposeSelection { start: 12, end: 12 });
    }

    #[test]
    fn long_list_continuation_preserves_unicode_and_number_overflow() {
        let old = format!("• {}", "界".repeat(350_000));
        let entered = format!("{old}\n");
        let (continued, cursor) = continue_list_edit(&old, &entered, entered.len()).unwrap();
        assert_eq!(continued, format!("{old}\n• "));
        assert_eq!(cursor as usize, continued.len());
        let old = format!("{}. é👩‍🚀", usize::MAX);
        let entered = format!("{old}\n");
        let (continued, _) = continue_list_edit(&old, &entered, entered.len()).unwrap();
        assert_eq!(continued, format!("{old}\n{}. ", usize::MAX));
        let (empty, cursor) =
            continue_list_edit("│ \u{2003}", "│ \u{2003}\n", "│ \u{2003}\n".len()).unwrap();
        assert!(empty.is_empty());
        assert_eq!(cursor, 0);
    }

    #[test]
    fn enter_continues_a_list_after_multibyte_text() {
        let mut document = RichComposeDocument::default();
        let original = "• café";
        document.synchronize(original, original.len() as i32, original.len() as i32);
        let entered = format!("{original}\n");
        let selection = document.synchronize(&entered, entered.len() as i32, entered.len() as i32);
        assert_eq!(document.text(), "• café\n• ");
        assert_eq!(selection.start as usize, document.text().len());
        document.history("undo").unwrap();
        assert_eq!(document.text(), original);
        document.history("redo").unwrap();
        assert_eq!(document.text(), "• café\n• ");
        assert_style_coverage(&document);
    }

    #[test]
    fn enter_on_empty_list_item_exits_the_list() {
        let mut document = RichComposeDocument::default();
        document.synchronize("• First\n• ", 14, 14);
        let selection = document.synchronize("• First\n• \n", 15, 15);
        assert_eq!(document.text(), "• First\n");
        assert_eq!(selection, ComposeSelection { start: 10, end: 10 });
    }

    #[test]
    fn pasted_http_urls_are_linked_automatically() {
        let mut document = RichComposeDocument::default();
        let text = "Read https://slint.dev/blog/slint-1.7-released for details.";
        document.synchronize(text, text.len() as i32, text.len() as i32);
        let link_start = "Read ".len();
        let link_end = text.find(" for details.").unwrap();
        let link = document
            .style_at(link_start)
            .unwrap()
            .link
            .as_ref()
            .unwrap();
        assert!(
            document
                .styles
                .iter()
                .filter(|run| run.range.start < link_end && run.range.end > link_start)
                .all(|run| Arc::ptr_eq(link, run.style.link.as_ref().unwrap()))
        );
        assert_eq!(
            document.body_html().as_deref(),
            Some(
                "<div>Read <a href=\"https://slint.dev/blog/slint-1.7-released\">https://slint.dev/blog/slint-1.7-released</a> for details.</div>"
            )
        );
    }

    #[test]
    fn selected_text_uses_the_supplied_link_destination() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Slint release", 0, 13);
        document.set_link("slint.dev/blog/slint-1.7-released", "Slint release", 0, 13);
        assert_eq!(
            document.active_link(),
            Some("https://slint.dev/blog/slint-1.7-released")
        );
        assert_eq!(
            document.body_html().as_deref(),
            Some(
                "<div><a href=\"https://slint.dev/blog/slint-1.7-released\">Slint release</a></div>"
            )
        );
    }

    #[test]
    fn undo_restores_text_and_formatting_together() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Hello", 0, 5);
        document.format("bold", "Hello", 0, 5);
        document.history("undo").unwrap();
        assert_eq!(document.body_html().as_deref(), Some("<div>Hello</div>"));
    }

    #[test]
    fn long_draft_history_stays_within_byte_budget_and_keeps_recent_undo() {
        let mut document = RichComposeDocument::default();
        let initial = "x".repeat(1024 * 1024);
        document.synchronize(&initial, initial.len() as i32, initial.len() as i32);
        for _ in 0..40 {
            document.insert_text("y");
        }

        assert!(document.history_retained_bytes() <= MAX_HISTORY_BYTES);
        assert_eq!(document.undo.len(), 41);
        assert!(document.history_retained_bytes() < 2 * 1024 * 1024);
        assert_eq!(document.styles.len(), 1);
        let latest = document.text().to_owned();
        document.history("undo").unwrap();
        assert_eq!(document.text().len(), latest.len() - 1);
        document.history("redo").unwrap();
        assert_eq!(document.text(), latest);

        document.history("undo").unwrap();
        document.insert_text("z");
        assert!(document.history("redo").is_none());
    }

    #[test]
    fn synchronized_long_unicode_edit_retains_only_changed_history_text() {
        let mut document = RichComposeDocument::default();
        let original = "é".repeat(512 * 1024);
        document.synchronize(&original, original.len() as i32, original.len() as i32);
        let edited = format!("{original}界");
        document.synchronize(&edited, edited.len() as i32, edited.len() as i32);
        let latest = document.undo.back().unwrap();
        assert_eq!(latest.before.text.as_ref(), "");
        assert_eq!(latest.after.text.as_ref(), "界");
        assert!(document.history_retained_bytes() < 2 * 1024 * 1024);
        document.history("undo").unwrap();
        assert_eq!(document.text(), original);
        document.history("redo").unwrap();
        assert_eq!(document.text(), edited);
        assert_style_coverage(&document);
    }

    #[test]
    fn small_style_edits_in_long_draft_retain_only_the_selection() {
        let mut document = RichComposeDocument::default();
        let draft = "x".repeat(1024 * 1024);
        document.synchronize(&draft, 0, 0);
        document.undo.clear();
        let start = (draft.len() / 2) as i32;
        let end = start + 1;
        let text_pointer = document.text.as_ptr();

        document.format("bold", &draft, start, end);
        let latest = document.undo.back().unwrap();
        assert_eq!(latest.before.text.as_ref(), "");
        assert_eq!(latest.before.span_len, 1);
        assert!(Arc::ptr_eq(&latest.before.text, &latest.after.text));
        assert!(document.history_retained_bytes() < 1024);
        assert!(document.active_marks().bold);
        document.history("undo").unwrap();
        assert!(!document.active_marks().bold);
        assert_eq!(document.text.as_ptr(), text_pointer);
        document.history("redo").unwrap();
        assert!(document.active_marks().bold);

        document.set_link("example.org", &draft, start, end);
        let latest = document.undo.back().unwrap();
        assert!(Arc::ptr_eq(&latest.before.text, &latest.after.text));
        assert!(latest.retained_bytes < 1024);
        document.history("undo").unwrap();
        assert_eq!(document.active_link(), None);
        document.history("redo").unwrap();
        assert_eq!(document.active_link(), Some("https://example.org"));
        assert_eq!(document.text.as_ptr(), text_pointer);
        assert_style_coverage(&document);
    }

    #[test]
    fn formatting_entire_long_draft_keeps_text_out_of_history() {
        let mut document = RichComposeDocument::default();
        let draft = "x".repeat(1024 * 1024);
        document.synchronize(&draft, 0, 0);
        document.undo.clear();
        document.format("bold", &draft, 0, draft.len() as i32);
        let transaction = document.undo.back().unwrap();
        assert_eq!(transaction.before.span_len, draft.len());
        assert_eq!(transaction.before.text.as_ref(), "");
        assert_eq!(transaction.after.text.as_ref(), "");
        assert!(transaction.retained_bytes < 1024);
        document.history("undo").unwrap();
        assert!(!document.active_marks().bold);
        document.history("redo").unwrap();
        assert!(document.active_marks().bold);
        assert_style_coverage(&document);
    }

    #[test]
    fn unicode_edits_preserve_compact_formatting_through_undo_and_redo() {
        let mut document = RichComposeDocument::default();
        let text = "Aé👩‍🚀Z";
        let bold_end = text.find('Z').unwrap();
        document.synchronize(text, 1, bold_end as i32);
        document.format("bold", text, 1, bold_end as i32);
        assert_eq!(document.styles.len(), 3);
        assert_style_coverage(&document);

        let after_accent = "Aé".len() as i32;
        document.update_selection(after_accent, after_accent);
        document.insert_text("界");
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>A<strong>é界👩‍🚀</strong>Z</div>")
        );
        assert_eq!(document.styles.len(), 3);
        assert_style_coverage(&document);

        let shortened = "Aé界Z";
        document.synchronize(shortened, shortened.len() as i32, shortened.len() as i32);
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>A<strong>é界</strong>Z</div>")
        );
        assert_style_coverage(&document);
        document.history("undo").unwrap();
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>A<strong>é界👩‍🚀</strong>Z</div>")
        );
        assert_style_coverage(&document);
        document.history("redo").unwrap();
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>A<strong>é界</strong>Z</div>")
        );
        assert_style_coverage(&document);
    }

    #[test]
    fn undo_replays_automatic_link_changes_and_block_formatting() {
        let mut document = RichComposeDocument::default();
        document.synchronize("http://a", 8, 8);
        assert_eq!(document.active_link(), None);
        document.insert_text("b");
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div><a href=\"http://ab\">http://ab</a></div>")
        );
        document.history("undo").unwrap();
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div><a href=\"http://a\">http://a</a></div>")
        );
        document.history("redo").unwrap();
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div><a href=\"http://ab\">http://ab</a></div>")
        );
        assert_style_coverage(&document);

        document.reset();
        document.synchronize("One\nTwo", 0, 7);
        document.format("bullet", "One\nTwo", 0, 7);
        assert_eq!(
            document.body_html().as_deref(),
            Some("<ul><li>One</li><li>Two</li></ul>")
        );
        document.history("undo").unwrap();
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>One</div><div>Two</div>")
        );
        document.history("redo").unwrap();
        assert_eq!(
            document.body_html().as_deref(),
            Some("<ul><li>One</li><li>Two</li></ul>")
        );
        assert_style_coverage(&document);
    }

    #[test]
    fn history_entry_limit_keeps_the_recent_128_edits() {
        let mut document = RichComposeDocument::default();
        for _ in 0..140 {
            document.insert_text("x");
        }
        assert_eq!(document.undo.len(), MAX_HISTORY);
        for _ in 0..MAX_HISTORY {
            document.history("undo").unwrap();
        }
        assert_eq!(document.text().len(), 140 - MAX_HISTORY);
        assert!(document.history("undo").is_none());
        for _ in 0..MAX_HISTORY {
            document.history("redo").unwrap();
        }
        assert_eq!(document.text().len(), 140);
        assert_style_coverage(&document);
    }

    #[test]
    fn a_marked_edit_is_followed_through_undo_redo_and_new_edits() {
        let mut document = RichComposeDocument::default();
        document.synchronize_key_edit("T", 1, 1, "T");
        document.replace_unformatted(1..1, "\n\n│ Original", 1);
        let mark = document.mark_last_edit().unwrap();
        assert_eq!(document.edit_state(mark), EditState::Applied);

        // Typing next to it doesn't join it.
        document.synchronize_key_edit("Ta\n\n│ Original", 2, 2, "a");
        document.history("undo").unwrap();
        assert_eq!(document.edit_state(mark), EditState::Applied);
        document.history("undo").unwrap();
        assert_eq!(document.text(), "T");
        assert_eq!(document.edit_state(mark), EditState::Undone);
        document.history("redo").unwrap();
        assert_eq!(document.edit_state(mark), EditState::Applied);

        // A new edit after undoing it takes it out of the history.
        document.history("undo").unwrap();
        document.synchronize_key_edit("Tb", 2, 2, "b");
        assert_eq!(document.edit_state(mark), EditState::Gone);

        // So does the history running out.
        document.replace_unformatted(2..2, "\n\n│ Again", 2);
        let again = document.mark_last_edit().unwrap();
        assert_ne!(again, mark);
        for _ in 0..MAX_HISTORY {
            document.insert_text("x");
        }
        assert_eq!(document.edit_state(again), EditState::Gone);
    }

    #[test]
    fn linked_characters_and_snapshots_share_one_link_allocation() {
        let mut document = RichComposeDocument::default();
        let label = "linked passage";
        document.synchronize(label, 0, label.len() as i32);
        document.set_link("example.org", label, 0, label.len() as i32);
        let first = document.styles[0].style.link.as_ref().unwrap().clone();
        assert!(
            document
                .styles
                .iter()
                .all(|run| Arc::ptr_eq(&first, run.style.link.as_ref().unwrap()))
        );

        document.insert_text("!");
        let snapshot_link = document.undo.back().unwrap().before.styles[0]
            .style
            .link
            .as_ref()
            .unwrap();
        assert!(Arc::ptr_eq(&first, snapshot_link));
        document.history("undo").unwrap();
        assert_eq!(document.active_link(), Some("https://example.org"));
        assert_eq!(
            document.styles[0].style.link.as_deref(),
            Some("https://example.org")
        );
    }

    #[test]
    fn memory_usage_counts_shared_style_only_payloads_once() {
        let mut document = RichComposeDocument::default();
        document.synchronize("linked passage", 0, 14);
        document.set_link("example.org", "linked passage", 0, 14);
        let transaction = document.undo.back().unwrap();
        assert!(Arc::ptr_eq(
            &transaction.before.text,
            &transaction.after.text
        ));
        let usage = document.memory_usage();
        let link = document.styles[0].style.link.as_ref().unwrap();
        assert_eq!(usage.link_bytes, fragment_text_bytes(link));
        assert!(usage.undo_bytes >= fragment_text_bytes(&transaction.before.text));
        assert_eq!(
            usage.total_bytes,
            std::mem::size_of::<RichComposeDocument>()
                + usage.text_capacity
                + usage.style_run_bytes
                + usage.link_bytes
                + usage.undo_bytes
                + usage.redo_bytes
        );
        document.history("undo").unwrap();
        let undone = document.memory_usage();
        assert_eq!(undone.link_bytes, usage.link_bytes);
        assert_eq!(document.text(), "linked passage");
    }

    #[test]
    fn transaction_budget_counts_a_shared_link_once_across_runs() {
        let link: Arc<str> = Arc::from("https://example.org/long/path");
        let text: Arc<str> = Arc::from("ab");
        let styles = vec![
            ComposeStyleRun {
                range: 0..1,
                style: CharacterStyle {
                    marks: BOLD,
                    link: Some(link.clone()),
                    ..CharacterStyle::default()
                },
            },
            ComposeStyleRun {
                range: 1..2,
                style: CharacterStyle {
                    marks: ITALIC,
                    link: Some(link.clone()),
                    ..CharacterStyle::default()
                },
            },
        ];
        let before = EditFragment {
            text: text.clone(),
            span_len: 2,
            empty_paragraph: None,
            styles: styles.clone(),
        };
        let after = EditFragment {
            text,
            span_len: 2,
            empty_paragraph: None,
            styles,
        };
        assert_eq!(
            transaction_bytes(&before, &after),
            fragment_text_bytes(&before.text)
                + (before.styles.capacity() + after.styles.capacity())
                    * std::mem::size_of::<ComposeStyleRun>()
                + fragment_text_bytes(&link)
        );
    }

    #[test]
    fn ordinary_key_edits_group_into_bounded_undo_steps() {
        let mut document = RichComposeDocument::default();
        for character in "hello".chars() {
            let mut next = document.text().to_owned();
            next.push(character);
            let end = next.len() as i32;
            document.synchronize_key_edit(&next, end, end, &character.to_string());
        }
        assert_eq!(document.undo.len(), 1);
        document.history("undo").unwrap();
        assert_eq!(document.text(), "");
        document.history("redo").unwrap();
        assert_eq!(document.text(), "hello");

        document.reset();
        for _ in 0..130 {
            let mut next = document.text().to_owned();
            next.push('x');
            let end = next.len() as i32;
            document.synchronize_key_edit(&next, end, end, "x");
        }
        assert_eq!(document.undo.len(), 3);
        document.history("undo").unwrap();
        assert_eq!(document.text().len(), 128);
    }

    #[test]
    fn typing_groups_break_on_selection_paste_and_ime_edits() {
        let mut document = RichComposeDocument::default();
        document.synchronize_key_edit("a", 1, 1, "a");
        document.synchronize_key_edit("ab", 2, 2, "b");
        document.update_selection(0, 0);
        document.update_selection(2, 2);
        document.synchronize_key_edit("abc", 3, 3, "c");
        assert_eq!(document.undo.len(), 2);

        document.synchronize("abcP", 4, 4); // Paste has no key context.
        document.synchronize_key_edit("abcPq", 5, 5, "q");
        document.synchronize("abcPq語", 8, 8); // IME commit has no key context.
        assert_eq!(document.undo.len(), 5);
        document.history("undo").unwrap();
        assert_eq!(document.text(), "abcPq");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "abcP");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "abc");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "ab");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "");
    }

    #[test]
    fn grouped_unicode_typing_in_middle_preserves_following_text() {
        let mut document = RichComposeDocument::default();
        document.synchronize("left right", 5, 5);
        document.synchronize_key_edit("left 語right", 8, 8, "語");
        document.synchronize_key_edit("left 語界right", 11, 11, "界");
        assert_eq!(document.undo.len(), 2);
        document.history("undo").unwrap();
        assert_eq!(document.text(), "left right");
        assert_eq!(document.selection(), ComposeSelection { start: 5, end: 5 });
        document.history("redo").unwrap();
        assert_eq!(document.text(), "left 語界right");
        assert_style_coverage(&document);
    }

    #[test]
    fn new_typing_after_partial_undo_discards_redo() {
        let mut document = RichComposeDocument::default();
        document.synchronize_key_edit("a", 1, 1, "a");
        document.synchronize_key_edit("ab", 2, 2, "b");
        document.synchronize_key_edit("ab ", 3, 3, " ");
        document.history("undo").unwrap();
        document.synchronize_key_edit("abc", 3, 3, "c");
        assert_eq!(document.text(), "abc");
        assert!(document.redo.is_empty());
        document.history("undo").unwrap();
        assert_eq!(document.text(), "ab");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "");
    }

    #[test]
    fn formatting_and_word_boundaries_break_typing_groups() {
        let mut document = RichComposeDocument::default();
        document.synchronize_key_edit("a", 1, 1, "a");
        document.synchronize_key_edit("ab", 2, 2, "b");
        document.synchronize_key_edit("ab ", 3, 3, " ");
        document.format("bold", "ab ", 0, 2);
        document.update_selection(3, 3);
        document.synchronize_key_edit("ab c", 4, 4, "c");
        assert_eq!(document.undo.len(), 4);
        document.history("undo").unwrap();
        assert_eq!(document.text(), "ab ");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "ab ");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "ab");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "");
    }

    #[test]
    fn rtl_grapheme_and_link_fixture_matches_original_edit_history() {
        // These checkpoints were captured from the original per-character
        // composer before the compact-run and transaction changes.
        let mut document = RichComposeDocument::default();
        let initial = "אבג e\u{301} 👩‍🚀\nمرحبا";
        let appended = format!("{initial}!");
        let plain_html = "<div dir=\"auto\">אבג e\u{301} 👩‍🚀</div><div dir=\"auto\">مرحبا</div>";
        let bold_html =
            "<div dir=\"auto\"><strong>אבג</strong> e\u{301} 👩‍🚀</div><div dir=\"auto\">مرحبا</div>";
        let link_html = "<div dir=\"auto\"><strong>אבג</strong> e\u{301} <a href=\"https://example.org/a?b=1&amp;c=2\">👩‍🚀</a></div><div dir=\"auto\">مرحبا</div>";
        let italic_html = "<div dir=\"auto\"><strong>אבג</strong> <em>e\u{301}</em> <a href=\"https://example.org/a?b=1&amp;c=2\">👩‍🚀</a></div><div dir=\"auto\">مرحبا</div>";
        let appended_html = "<div dir=\"auto\"><strong>אבג</strong> <em>e\u{301}</em> <a href=\"https://example.org/a?b=1&amp;c=2\">👩‍🚀</a></div><div dir=\"auto\">مرحبا!</div>";
        let href = "https://example.org/a?b=1&c=2";
        let plain_runs = [(0..33, 0, None)];
        let bold_runs = [(0..6, BOLD, None), (6..33, 0, None)];
        let link_runs = [
            (0..6, BOLD, None),
            (6..11, 0, None),
            (11..22, 0, Some(href)),
            (22..33, 0, None),
        ];
        let italic_runs = [
            (0..6, BOLD, None),
            (6..7, 0, None),
            (7..10, ITALIC, None),
            (10..11, 0, None),
            (11..22, 0, Some(href)),
            (22..33, 0, None),
        ];
        let appended_runs = [
            (0..6, BOLD, None),
            (6..7, 0, None),
            (7..10, ITALIC, None),
            (10..11, 0, None),
            (11..22, 0, Some(href)),
            (22..34, 0, None),
        ];

        document.synchronize(initial, 33, 33);
        assert_fixture_state(&document, initial, plain_html, (33, 33), &plain_runs);
        document.format("bold", initial, 0, 6);
        assert_fixture_state(&document, initial, bold_html, (0, 6), &bold_runs);
        document.set_link("example.org/a?b=1&c=2", initial, 11, 22);
        assert_fixture_state(&document, initial, link_html, (11, 22), &link_runs);
        document.format("italic", initial, 7, 10);
        assert_fixture_state(&document, initial, italic_html, (7, 10), &italic_runs);
        document.update_selection(33, 33);
        document.synchronize(&appended, 34, 34);
        assert_fixture_state(
            &document,
            &appended,
            appended_html,
            (34, 34),
            &appended_runs,
        );

        document.history("undo").unwrap();
        assert_fixture_state(&document, initial, italic_html, (33, 33), &italic_runs);
        document.history("undo").unwrap();
        assert_fixture_state(&document, initial, link_html, (7, 10), &link_runs);
        document.history("undo").unwrap();
        assert_fixture_state(&document, initial, bold_html, (11, 22), &bold_runs);
        document.history("undo").unwrap();
        assert_fixture_state(&document, initial, plain_html, (0, 6), &plain_runs);

        document.history("redo").unwrap();
        assert_fixture_state(&document, initial, bold_html, (11, 22), &bold_runs);
        document.history("redo").unwrap();
        assert_fixture_state(&document, initial, link_html, (7, 10), &link_runs);
        document.history("redo").unwrap();
        assert_fixture_state(&document, initial, italic_html, (33, 33), &italic_runs);
        document.history("redo").unwrap();
        assert_fixture_state(
            &document,
            &appended,
            appended_html,
            (34, 34),
            &appended_runs,
        );
    }

    #[test]
    fn rtl_block_modes_and_line_break_fixture_matches_original_history() {
        let mut document = RichComposeDocument::default();
        let plain = "שלום\nمرحبا\nCafe\u{301}";
        let bullet = "• שלום\n• مرحبا\n• Cafe\u{301}";
        let continued = "• שלום\n• مرحبا\n• Cafe\u{301}\n• ";
        let numbered = "1. שלום\n2. مرحبا\n3. Cafe\u{301}\n4. ";
        let quoted = "│ שלום\n│ مرحبا\n│ Cafe\u{301}\n│ ";
        let plain_html =
            "<div dir=\"auto\">שלום</div><div dir=\"auto\">مرحبا</div><div>Cafe\u{301}</div>";
        let bullet_html =
            "<ul><li dir=\"auto\">שלום</li><li dir=\"auto\">مرحبا</li><li>Cafe\u{301}</li></ul>";
        let continued_html = "<ul><li dir=\"auto\">שלום</li><li dir=\"auto\">مرحبا</li><li>Cafe\u{301}</li><li></li></ul>";
        let numbered_html = "<ol><li dir=\"auto\">שלום</li><li dir=\"auto\">مرحبا</li><li>Cafe\u{301}</li><li></li></ol>";
        let quoted_html = "<blockquote><div dir=\"auto\">שלום</div><div dir=\"auto\">مرحبا</div><div>Cafe\u{301}</div><div><br></div></blockquote>";

        document.synchronize(plain, 0, 26);
        assert_fixture_state(&document, plain, plain_html, (0, 26), &[(0..26, 0, None)]);
        document.format("bullet", plain, 0, 26);
        assert_fixture_state(&document, bullet, bullet_html, (4, 38), &[(0..38, 0, None)]);
        let entered = format!("{bullet}\n");
        document.synchronize(&entered, entered.len() as i32, entered.len() as i32);
        assert_fixture_state(
            &document,
            continued,
            continued_html,
            (43, 43),
            &[(0..43, 0, None)],
        );
        document.history("undo").unwrap();
        assert_fixture_state(&document, bullet, bullet_html, (4, 38), &[(0..38, 0, None)]);
        document.history("undo").unwrap();
        assert_fixture_state(&document, plain, plain_html, (0, 26), &[(0..26, 0, None)]);
        document.history("redo").unwrap();
        assert_fixture_state(&document, bullet, bullet_html, (4, 38), &[(0..38, 0, None)]);
        document.history("redo").unwrap();
        assert_fixture_state(
            &document,
            continued,
            continued_html,
            (43, 43),
            &[(0..43, 0, None)],
        );

        document.format("number", continued, 0, 43);
        assert_fixture_state(
            &document,
            numbered,
            numbered_html,
            (3, 39),
            &[(0..39, 0, None)],
        );
        document.format("quote", numbered, 0, 39);
        assert_fixture_state(&document, quoted, quoted_html, (4, 43), &[(0..43, 0, None)]);
        document.history("undo").unwrap();
        assert_fixture_state(
            &document,
            numbered,
            numbered_html,
            (0, 39),
            &[(0..39, 0, None)],
        );
        document.history("undo").unwrap();
        assert_fixture_state(
            &document,
            continued,
            continued_html,
            (0, 43),
            &[(0..43, 0, None)],
        );
        document.history("redo").unwrap();
        assert_fixture_state(
            &document,
            numbered,
            numbered_html,
            (0, 39),
            &[(0..39, 0, None)],
        );
        document.history("redo").unwrap();
        assert_fixture_state(&document, quoted, quoted_html, (4, 43), &[(0..43, 0, None)]);
    }

    #[test]
    fn html_is_escaped_before_formatting() {
        let mut document = RichComposeDocument::default();
        document.synchronize("<script>&", 0, 9);
        document.format("underline", "<script>&", 0, 9);
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div><u>&lt;script&gt;&amp;</u></div>")
        );
    }

    #[test]
    fn combined_native_styles_remain_one_unmodified_text_run() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Hello & welcome", 0, 15);
        document.format("bold", "Hello & welcome", 0, 15);
        document.format("underline", "Hello & welcome", 0, 15);
        document.format("strike", "Hello & welcome", 0, 15);
        document.format("code", "Hello & welcome", 0, 15);

        assert_eq!(document.text(), "Hello & welcome");
        assert_eq!(document.style_runs().len(), 1);
        assert_eq!(document.style_runs()[0].range, 0..15);
        assert_eq!(
            document.style_runs()[0].style.marks,
            BOLD | UNDERLINE | STRIKE | CODE
        );
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div><strong><s><u><code>Hello &amp; welcome</code></u></s></strong></div>")
        );
    }

    fn html_for(text: &str) -> String {
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.body_html().unwrap()
    }

    #[test]
    fn outgoing_lists_keep_markers_on_each_items_start_edge() {
        let text = "3. موعد\n4. Review\n5. غداً\n8. Next\n• Ada\n• שלום";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let sent = document
            .body_html_with(HtmlPurpose::Outgoing, false, None, |_| None)
            .unwrap();
        assert_eq!(
            sent,
            concat!(
                r#"<ol start="3" dir="rtl"><li dir="rtl">موعد</li>"#,
                r#"<li dir="ltr" style="text-align:left;margin-left:2.5em">Review</li>"#,
                r#"<li dir="rtl">غداً</li></ol><ol start="8"><li>Next</li></ol>"#,
                r#"<ul><li>Ada</li><li dir="rtl" style="text-align:right;margin-right:2.5em">שלום</li></ul>"#,
            )
        );
        assert_eq!(document.plain_text(), text);
        let draft = document.body_html().unwrap();
        assert!(draft.starts_with(r#"<ol start="3"><li dir="auto">موعد</li><li>Review</li>"#));
        assert!(!draft.contains("margin-"));
        let mut reopened = RichComposeDocument::default();
        reopened.load_html(&draft, text).unwrap();
        assert_eq!(reopened.style_runs(), document.style_runs());
        let sanitized = flectar_mail_core::mime::sanitize_html(&sent);
        reopened.load_html(&sanitized, text).unwrap();
        assert_eq!(
            reopened.body_html_with(HtmlPurpose::Outgoing, false, None, |_| None),
            Some(sent)
        );
    }

    #[test]
    fn nested_lists_keep_their_own_direction_and_reopen_as_editable() {
        let text = "1. موعد\n\t• Review\n\t• إنهاء\n2. غداً";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let sent = document
            .body_html_with(HtmlPurpose::Outgoing, false, None, |_| None)
            .unwrap();
        assert_eq!(
            sent,
            concat!(
                r#"<ol dir="rtl"><li dir="rtl">موعد<ul dir="ltr"><li>Review</li>"#,
                r#"<li dir="rtl" style="text-align:right;margin-right:2.5em">إنهاء</li></ul></li>"#,
                r#"<li dir="rtl">غداً</li></ol>"#,
            )
        );
        let draft = reopened(&document);
        assert_eq!(draft.text(), text);
        assert_eq!(draft.style_runs(), document.style_runs());
    }

    #[test]
    fn nested_items_keep_to_their_own_side_below_an_aligned_one() {
        for (text, kind, sent, draft) in [
            (
                "• Title\n\t• First\n\t\t• Deep\n• Next",
                "align:center",
                "<ul><li style=\"text-align:center\">Title<ul style=\"text-align:left\"><li>First\
                 <ul><li>Deep</li></ul></li></ul></li><li>Next</li></ul>",
                "<ul><li style=\"text-align:center\">Title<ul><li>First\
                 <ul><li>Deep</li></ul></li></ul></li><li>Next</li></ul>",
            ),
            (
                "• Title\n\t• موعد",
                "align:center",
                "<ul><li style=\"text-align:center\">Title\
                 <ul dir=\"rtl\" style=\"text-align:right\"><li dir=\"rtl\">موعد</li></ul></li></ul>",
                "<ul><li style=\"text-align:center\">Title<ul><li dir=\"auto\">موعد</li></ul></li></ul>",
            ),
            // An item turned around in its list names its side too.
            (
                "• Ada\n• موعد\n\t• Review",
                "",
                "<ul><li>Ada</li><li dir=\"rtl\" style=\"text-align:right;margin-right:2.5em\">موعد\
                 <ul dir=\"ltr\" style=\"text-align:left\"><li>Review</li></ul></li></ul>",
                "<ul><li>Ada</li><li dir=\"auto\">موعد<ul dir=\"auto\"><li>Review</li></ul></li></ul>",
            ),
            (
                "• Ada\n\t• Review",
                "direction:ltr",
                "<ul><li dir=\"ltr\">Ada<ul><li>Review</li></ul></li></ul>",
                "<ul><li dir=\"ltr\">Ada<ul><li>Review</li></ul></li></ul>",
            ),
        ] {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            if !kind.is_empty() {
                document.format(kind, text, 4, 4);
            }
            let outgoing = |document: &RichComposeDocument| {
                document.body_html_with(HtmlPurpose::Outgoing, false, None, |_| None)
            };
            assert_eq!(outgoing(&document).as_deref(), Some(sent));
            assert_eq!(document.body_html().as_deref(), Some(draft));
            let draft = reopened(&document);
            assert_eq!(draft.text(), text);
            assert_eq!(draft.style_runs(), document.style_runs());
            // A message taken back with Undo reopens as it was sent.
            let mut unsent = RichComposeDocument::default();
            unsent.load_html(sent, text).unwrap();
            assert_eq!(outgoing(&unsent).as_deref(), Some(sent));
        }
    }

    #[test]
    fn indented_headings_keep_their_explicit_direction_on_reopen() {
        let text = "\tAlex و ليلى";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format("direction:rtl", text, 2, 2);
        document.format("heading:2", text, 2, 2);
        let html = document.body_html().unwrap();
        assert_eq!(
            html,
            r#"<h2 dir="rtl" style="margin:0;margin-right:40px">Alex و ليلى</h2>"#
        );
        assert_eq!(reopened(&document).body_html().unwrap(), html);
    }

    #[test]
    fn numbered_lists_keep_the_numbers_the_composer_shows() {
        assert_eq!(
            html_for("1. First point\n\n2. Second point"),
            "<ol><li>First point</li></ol><div><br></div><ol start=\"2\"><li>Second point</li></ol>"
        );
        assert_eq!(
            html_for("1. one\n2. two\nA note\n3. three"),
            "<ol><li>one</li><li>two</li></ol><div>A note</div><ol start=\"3\"><li>three</li></ol>"
        );
        assert_eq!(
            html_for("2. two\n3. three"),
            "<ol start=\"2\"><li>two</li><li>three</li></ol>"
        );
        assert_eq!(
            html_for("1. a\n2. b\n5. c"),
            "<ol><li>a</li><li>b</li></ol><ol start=\"5\"><li>c</li></ol>"
        );
        assert_eq!(
            html_for("2026. was a good year"),
            "<ol start=\"2026\"><li>was a good year</li></ol>"
        );
        assert_eq!(
            html_for("99999999999. too long for a list"),
            "<div>99999999999. too long for a list</div>"
        );
        // Lists count in signed 32 bits, and leading zeros show as typed.
        assert_eq!(
            html_for("2147483647. last"),
            "<ol start=\"2147483647\"><li>last</li></ol>"
        );
        assert_eq!(
            html_for("4155550123. Call me"),
            "<div>4155550123. Call me</div>"
        );
        assert_eq!(
            html_for("01. Intro\n02. Scope\n0. Zero"),
            "<div>01. Intro</div><div>02. Scope</div><ol start=\"0\"><li>Zero</li></ol>"
        );
    }

    #[test]
    fn crlf_line_ends_keep_their_blank_lines() {
        let text = "Para one\r\n\r\n1. item\r\nPara two";
        let html = html_for(text);
        assert_eq!(
            html,
            "<div>Para one</div><div><br></div><ol><li>item</li></ol><div>Para two</div>"
        );
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        assert_eq!(document.text(), "Para one\n\n1. item\nPara two");
        assert_eq!(reopened(&document).text(), document.text());

        // A draft's plain text can come back from the server with them, and the start of a
        // saved reply ends where it does in that text.
        let mut from_server = RichComposeDocument::default();
        from_server
            .load_html(&html, text)
            .expect("the draft's own HTML");
        assert_eq!(from_server.text(), document.text());
        assert_eq!(from_server.body_html(), Some(html.clone()));
        let saved = format!("{text}\r\n\r\nOn Monday, Pat wrote:\r\n> Hello");
        let mut start = RichComposeDocument::default();
        assert_eq!(start.load_html_start(&html, &saved), Some(text.len()));
        assert_eq!(start.text(), document.text());
    }

    #[test]
    fn line_breaks_come_in_as_lf() {
        for line_break in [
            "\r\n", "\r", "\u{b}", "\u{c}", "\u{1c}", "\u{1d}", "\u{1e}", "\u{85}", "\u{2028}",
            "\u{2029}",
        ] {
            // Pasted, with the caret after it, as the text input leaves it.
            let pasted = format!("Café{line_break}next{line_break}{line_break}last");
            let mut document = RichComposeDocument::default();
            let end = pasted.len() as i32;
            let selection = document.synchronize_key_edit(&pasted, end, end, "");
            assert_eq!(document.text(), "Café\nnext\n\nlast", "{line_break:?}");
            let end = document.text().len() as i32;
            assert_eq!(
                selection,
                ComposeSelection { start: end, end },
                "{line_break:?}"
            );
            assert_eq!(document.selection(), selection, "{line_break:?}");
            assert_style_coverage(&document);
        }
        // An LF before a CR doesn't go with it, as one after it does.
        let mut document = RichComposeDocument::default();
        document.load("a\n\rb\r\r\nc", 0, 0);
        assert_eq!(document.text(), "a\n\nb\n\nc");
    }

    #[test]
    fn a_selection_keeps_its_place_by_line_breaks_that_become_lf() {
        // The ends of a selection go where they were, after and before line breaks.
        let mut document = RichComposeDocument::default();
        document.load("Hi", 2, 2);
        let pasted = "Hi one\r\ntwo\r\nthree";
        let selection = document.synchronize_key_edit(pasted, 3, pasted.len() as i32, "");
        assert_eq!(document.text(), "Hi one\ntwo\nthree");
        assert_eq!(selection, ComposeSelection { start: 3, end: 16 });

        // Formatting and links find their words in text that still has CRLF, as the text
        // input can hand it over.
        let text = "Ask Pat\r\nabout the plan";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let plan = text.find("plan").unwrap() as i32;
        let selection = document.format("bold", text, plan, plan + 4);
        assert_eq!(
            selection,
            ComposeSelection {
                start: plan - 1,
                end: plan + 3
            }
        );
        let about = text.find("about").unwrap() as i32;
        document.set_link("example.org", text, about, about + 5);
        assert_eq!(
            document.body_html().as_deref(),
            Some(
                "<div>Ask Pat</div><div><a href=\"https://example.org\">about</a> the <strong>plan</strong></div>"
            )
        );
    }

    #[test]
    fn inserted_and_replaced_text_comes_in_with_lf() {
        let mut document = RichComposeDocument::default();
        document.load("Hi", 2, 2);
        let selection = document.insert_text(" one\r\ntwo");
        assert_eq!(document.text(), "Hi one\ntwo");
        assert_eq!(selection, ComposeSelection { start: 10, end: 10 });

        // A forwarded original keeps its line ends from the message, and the caret goes after
        // it, or stays before it.
        let selection = document.replace_unformatted(10..10, "\r\n\r\nPat wrote:\r\n│ Hello", 10);
        assert_eq!(document.text(), "Hi one\ntwo\n\nPat wrote:\n│ Hello");
        assert_eq!(selection, ComposeSelection { start: 10, end: 10 });
        let selection = document.replace_unformatted(0..0, "Fwd\r\n", 5);
        assert_eq!(document.text(), "Fwd\nHi one\ntwo\n\nPat wrote:\n│ Hello");
        assert_eq!(selection, ComposeSelection { start: 4, end: 4 });
        assert_style_coverage(&document);

        let mut document = RichComposeDocument::default();
        document.load("one two", 7, 7);
        let selection = document.revise(0..7, "one\r\ntwo", false).unwrap();
        assert_eq!(document.text(), "one\ntwo");
        assert_eq!(selection, ComposeSelection { start: 7, end: 7 });
        assert_style_coverage(&document);
    }

    #[test]
    fn quoted_lines_share_one_blockquote() {
        assert_eq!(
            html_for("│ first\n│ second\n│ \nAfter"),
            "<blockquote><div>first</div><div>second</div><div><br></div></blockquote><div>After</div>"
        );
    }

    #[test]
    fn offsets_move_with_the_line_breaks_that_become_lf() {
        // One between a CR and its LF goes to the end of the line they end.
        let text = "a\r\nb\rc\u{2029}d";
        let mut offsets: Vec<usize> = (0..=text.len()).collect();
        assert_eq!(with_lf_line_breaks_at(text, &mut offsets), "a\nb\nc\nd");
        assert_eq!(offsets, [0, 1, 1, 2, 3, 4, 5, 5, 5, 6, 7]);
        assert!(matches!(with_lf_line_breaks("a\nb"), Cow::Borrowed("a\nb")));
    }

    #[test]
    fn spaces_html_would_collapse_are_written_as_no_break_spaces() {
        assert_eq!(
            html_for("  two  spaces "),
            "<div>&nbsp;&nbsp;two &nbsp;spaces&nbsp;</div>"
        );
        assert_eq!(html_for("one space"), "<div>one space</div>");
        assert_eq!(html_for("a\tb"), "<div>a&nbsp;&nbsp;&nbsp;&nbsp;b</div>");

        let mut document = RichComposeDocument::default();
        document.load("Hello  world", 0, 0);
        document.format("bold", "Hello  world", 0, 6);
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div><strong>Hello </strong>&nbsp;world</div>")
        );
    }

    fn reopened(document: &RichComposeDocument) -> RichComposeDocument {
        let mut reopened = RichComposeDocument::default();
        let html = document.body_html().unwrap();
        let selection = reopened
            .load_html(&html, document.text())
            .expect("the draft's own HTML");
        let end = reopened.text().len() as i32;
        assert_eq!(selection, ComposeSelection { start: end, end });
        reopened
    }

    #[test]
    fn a_reopened_draft_keeps_its_formatting() {
        let text = "Hi  team,\nRead https://example.org/notes and the plan.\n• שלום\n• Café 👩‍🚀\n1. first\n2. second\n7. seventh\n│ quoted\n│ \nBye ";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let bold = text.find("team").unwrap();
        document.format("bold", text, bold as i32, (bold + 4) as i32);
        let plan = text.find("the plan").unwrap();
        document.set_link("example.com/plan", text, plan as i32, (plan + 8) as i32);
        document.format("italic", text, plan as i32, (plan + 3) as i32);
        let cafe = text.find("Café").unwrap();
        document.format("code", text, cafe as i32, (cafe + "Café".len()) as i32);
        let quoted = text.find("quoted").unwrap();
        document.format("strike", text, quoted as i32, (quoted + 6) as i32);
        document.format("underline", text, 0, 2);

        let mut reopened = reopened(&document);
        assert_eq!(reopened.text(), document.text());
        assert_eq!(reopened.body_html(), document.body_html());
        assert_style_coverage(&reopened);
        assert_eq!(reopened.history("undo"), None);
    }

    #[test]
    fn a_draft_that_came_back_as_format_flowed_keeps_its_formatting() {
        // Text sent as format=flowed comes back without the spaces that
        // ended its lines, an empty quote line's included.
        let written = "Hi team, \nBold words  \n│ quoted\n│ \n│ more\nBye";
        let came_back = "Hi team,\nBold words\n│ quoted\n│\n│ more\nBye";
        let reopens_as = "Hi team,\nBold words\n│ quoted\n│ \n│ more\nBye";
        let formatted = |text: &str| {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            let bold = text.find("Bold").unwrap();
            document.format("bold", text, bold as i32, (bold + 4) as i32);
            let more = text.find("more").unwrap();
            document.format("italic", text, more as i32, (more + 4) as i32);
            document
        };
        let html = formatted(written).body_html().unwrap();
        let expected = formatted(reopens_as);

        let mut reopened = RichComposeDocument::default();
        reopened
            .load_html(&html, came_back)
            .expect("the draft's own HTML");
        assert_eq!(reopened.text(), reopens_as);
        assert_eq!(reopened.body_html(), expected.body_html());
        assert_style_coverage(&reopened);

        // So does the start of a saved reply, above the original it quotes.
        let mut start = RichComposeDocument::default();
        let saved = format!("{came_back}\n\nOn Monday, Pat wrote:\n> Hello");
        assert_eq!(start.load_html_start(&html, &saved), Some(came_back.len()));
        assert_eq!(start.text(), reopens_as);
        assert_eq!(start.body_html(), expected.body_html());
    }

    #[test]
    fn quote_blocks_are_sent_as_plain_text_quotes() {
        assert_eq!(
            with_plain_text_quotes("Thanks\n\nPat wrote:\n│ Hello\n│ \n│ > earlier\nBye"),
            "Thanks\n\nPat wrote:\n> Hello\n>\n>> earlier\nBye"
        );
        // Plain text writes quote blocks with its quote marks too, and the
        // caret keeps its place in the text.
        let mut document = RichComposeDocument::default();
        let text = "Thanks\n│ Hello there\nBye";
        let caret = text.find("there").unwrap() as i32;
        document.load(text, caret, caret);
        let selection = document.make_plain().unwrap();
        assert_eq!(document.text(), "Thanks\n> Hello there\nBye");
        let there = document.text().find("there").unwrap() as i32;
        assert_eq!((selection.start, selection.end), (there, there));
        assert_eq!(with_plain_text_quotes("No quotes"), "No quotes");
    }

    #[test]
    fn text_moved_in_takes_no_formatting_from_the_caret() {
        let mut document = RichComposeDocument::default();
        document.load("Thanks", 0, 0);
        document.format("bold", "Thanks", 0, 6);
        document.update_selection(6, 6);
        let selection = document.replace_unformatted(6..6, "\n\nPat wrote:\n│ Hi", 6);
        assert_eq!(document.text(), "Thanks\n\nPat wrote:\n│ Hi");
        assert_eq!(selection, ComposeSelection { start: 6, end: 6 });
        assert_eq!(
            document.body_html().as_deref(),
            Some(
                "<div><strong>Thanks</strong></div><div><br></div><div>Pat wrote:</div>\
                 <blockquote><div>Hi</div></blockquote>"
            )
        );
        assert_style_coverage(&document);
        document.history("undo");
        assert_eq!(document.text(), "Thanks");
    }

    #[test]
    fn a_link_set_by_hand_on_an_address_survives_reopening() {
        let text = "see (https://a.example) or <https://b.example>";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        for address in ["https://a.example", "https://b.example"] {
            let start = text.find(address).unwrap();
            document.set_link(address, text, start as i32, (start + address.len()) as i32);
        }
        let reopened = reopened(&document);
        assert_eq!(reopened.body_html(), document.body_html());
        assert!(
            reopened
                .body_html()
                .unwrap()
                .contains("href=\"https://b.example\"")
        );
    }

    #[test]
    fn a_reopened_automatic_link_still_follows_its_text() {
        let mut document = RichComposeDocument::default();
        document.load("See https://a.example", 0, 0);
        let mut reopened = reopened(&document);
        reopened.insert_text("/b");
        assert_eq!(
            reopened.body_html().as_deref(),
            Some("<div>See <a href=\"https://a.example/b\">https://a.example/b</a></div>")
        );
    }

    #[test]
    fn drafts_saved_by_earlier_versions_and_server_copies_reopen() {
        let mut document = RichComposeDocument::default();
        let selection = document.load_html(
            "<blockquote>one</blockquote><blockquote><br></blockquote><ol><li>a</li><li>b</li></ol>",
            "│ one\n│ \n1. a\n2. b",
        );
        assert!(selection.is_some());
        assert_eq!(document.text(), "│ one\n│ \n1. a\n2. b");

        let selection = document.load_html(
            "<html><head><meta charset=\"utf-8\"></head><body><div>Hi <a href=\"https://x.example/\" rel=\"noopener noreferrer\">there</a></div>\n<div><br></div></body></html>",
            "Hi there\n",
        );
        assert!(selection.is_some());
        assert_eq!(document.text(), "Hi there\n");
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>Hi <a href=\"https://x.example/\">there</a></div><div><br></div>")
        );
    }

    #[test]
    fn markup_the_composer_cannot_write_is_left_to_the_plain_text() {
        for (html, text) in [
            ("<p>Paragraph</p>", "Paragraph"),
            ("<table><tr><td>cell</td></tr></table>", "cell"),
            ("<div style=\"color:red\">red</div>", "red"),
            ("<div><img src=\"cid:logo\" alt=\"Logo\"></div>", "Logo"),
            (
                "<ul><li>one<ul><li>nested</li></ul></li></ul>",
                "• one\n• nested",
            ),
            (
                "<blockquote><blockquote>nested</blockquote></blockquote>",
                "│ nested",
            ),
            ("<h1>Heading</h1>", "Heading"),
            (
                "<style>div { color: red }</style><div>styled</div>",
                "styled",
            ),
            ("", ""),
        ] {
            let mut document = RichComposeDocument::default();
            document.load("unchanged", 0, 0);
            assert_eq!(document.load_html(html, text), None, "{html}");
            assert_eq!(document.text(), "unchanged");
        }
    }

    #[test]
    fn imported_links_keep_only_web_and_mail_addresses() {
        let mut document = RichComposeDocument::default();
        document
            .load_html(
                "<div><a href=\"javascript:alert(1)\">x</a> <a href=\"mailto:a@example.org\">mail</a></div>",
                "x mail",
            )
            .unwrap();
        assert_eq!(document.text(), "x mail");
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>x <a href=\"mailto:a@example.org\">mail</a></div>")
        );
    }

    #[test]
    fn drafts_whose_html_lost_numbers_or_spacing_reopen_as_their_text() {
        // Earlier versions saved HTML without list numbers or spacing; only
        // the plain text still says what these drafts hold.
        for (html, text) in [
            (
                "<ol><li>Budget</li></ol><div><br></div><ol><li>Hiring</li></ol>",
                "1. Budget\n\n2. Hiring",
            ),
            (
                "<div>Agenda:</div><ol><li>A</li><li>B</li></ol>",
                "Agenda:\n3. A\n4. B",
            ),
            ("<ol><li>was a good year</li></ol>", "2026. was a good year"),
            ("<div>    indented</div>", "    indented"),
            ("<div>a</div><div>   </div><div>b</div>", "a\n   \nb"),
        ] {
            let mut document = RichComposeDocument::default();
            document.load("unchanged", 0, 0);
            assert_eq!(document.load_html(html, text), None, "{text:?}");
            assert_eq!(document.text(), "unchanged");
        }
    }

    #[test]
    fn tabs_no_break_spaces_and_crlf_reopen_as_loaded() {
        let text = "Qty:\t3\u{a0}boxes\r\nNext line";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let boxes = text.find("boxes").unwrap();
        document.format("bold", text, boxes as i32, (boxes + 5) as i32);
        let next = text.find("Next").unwrap();
        document.format("italic", text, next as i32, (next + 4) as i32);
        assert_eq!(document.text(), "Qty:\t3\u{a0}boxes\nNext line");
        let next = document.text().find("Next").unwrap();
        assert_eq!(document.style_at(next).unwrap().marks, ITALIC);
        assert_eq!(document.style_at(next + 4).unwrap().marks, 0);

        let reopened = reopened(&document);
        assert_eq!(reopened.text(), document.text());
        assert_eq!(reopened.body_html(), document.body_html());
        assert_style_coverage(&reopened);

        // Also from a draft whose plain text came back with CRLF.
        let html = document.body_html().unwrap();
        let mut from_server = RichComposeDocument::default();
        from_server
            .load_html(&html, text)
            .expect("the draft's own HTML");
        assert_eq!(from_server.text(), document.text());
        assert_eq!(from_server.body_html(), Some(html));
        assert_style_coverage(&from_server);
    }

    #[test]
    fn positions_follow_edits_before_after_and_beside_them() {
        let mut document = RichComposeDocument::default();
        document.load("Teh cat sat on teh mat", 0, 0);
        let start = document.revision();
        let first = 0..3;
        let second = 15..18;

        // Typing at the start moves both words along.
        document.synchronize_key_edit("Oh, Teh cat sat on teh mat", 4, 4, "");
        assert_eq!(
            document.follow(start, first.clone()),
            Followed::Bordered(4..7)
        );
        assert_eq!(
            document.follow(start, second.clone()),
            Followed::Kept(19..22)
        );

        // Bold changes no text and moves nothing.
        let text = document.text().to_owned();
        document.format("bold", &text, 8, 11);
        assert_eq!(
            document.follow(start, second.clone()),
            Followed::Kept(19..22)
        );

        // Editing inside the second word loses it; the first is kept.
        document.synchronize_key_edit("Oh, Teh cat sat on the mat", 21, 21, "");
        assert_eq!(document.follow(start, second.clone()), Followed::Lost);
        assert_eq!(
            document.follow(start, first.clone()),
            Followed::Bordered(4..7)
        );

        // Undo and redo are edits like any other.
        let typed = document.revision();
        document.history("undo");
        assert_eq!(document.text(), "Oh, Teh cat sat on teh mat");
        assert_eq!(document.follow(typed, 4..7), Followed::Kept(4..7));
        document.history("redo");
        assert_eq!(document.follow(typed, 4..7), Followed::Kept(4..7));

        // A word typed onto the end of another borders it.
        let now = document.revision();
        document.synchronize_key_edit("Oh, Tehh cat sat on the mat", 8, 8, "h");
        assert_eq!(document.follow(now, 4..7), Followed::Bordered(4..7));
    }

    #[test]
    fn positions_from_before_a_reset_or_too_many_edits_are_lost() {
        let mut document = RichComposeDocument::default();
        document.load("Teh cat", 0, 0);
        let loaded = document.revision();
        document.reset();
        assert_eq!(document.follow(loaded, 0..3), Followed::Lost);

        document.load("Teh cat", 0, 0);
        let loaded = document.revision();
        let mut text = String::from("Teh cat");
        for _ in 0..MAX_TEXT_CHANGES + 1 {
            text.push('!');
            let end = text.len() as i32;
            document.synchronize_key_edit(&text, end, end, "!");
        }
        assert_eq!(document.follow(loaded, 0..3), Followed::Lost);
        let recent = document.revision();
        assert_eq!(document.follow(recent, 0..3), Followed::Kept(0..3));
        assert_eq!(document.follow(recent + 1, 0..3), Followed::Lost);
    }

    #[test]
    fn a_replaced_word_keeps_its_formatting_and_undoes_in_one_step() {
        let mut document = RichComposeDocument::default();
        document.load("We recieve it", 0, 0);
        let text = document.text().to_owned();
        document.format("bold", &text, 3, 10);
        let selection = document.replace_word(3..10, "receive");
        assert_eq!(document.text(), "We receive it");
        assert_eq!(selection, ComposeSelection { start: 10, end: 10 });
        let bold = document
            .style_runs()
            .iter()
            .find(|run| run.range.start == 3)
            .unwrap();
        assert_eq!(bold.range, 3..10);
        assert_ne!(bold.style.marks & BOLD, 0);
        document.history("undo");
        assert_eq!(document.text(), "We recieve it");
    }

    #[test]
    fn a_syllable_that_grows_keeps_the_chosen_style_and_undoes_step_by_step() {
        let mut document = RichComposeDocument::default();
        document.synchronize("a ", 2, 2);
        document.format("bold", "a ", 2, 2);
        for text in ["a ㅎ", "a 하", "a 한"] {
            let end = text.len() as i32;
            document.synchronize(text, end, end);
            let bold = document.style_runs().last().unwrap();
            assert_eq!(bold.range, 2..text.len());
            assert_ne!(bold.style.marks & BOLD, 0);
        }
        for text in ["a 하", "a ㅎ", "a "] {
            document.history("undo").unwrap();
            assert_eq!(document.text(), text);
        }
    }

    #[test]
    fn colors_sizes_and_fonts_go_out_as_spans_and_reopen() {
        let text = "Red big serif highlighted plain";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let at = |word: &str| {
            let start = text.find(word).unwrap();
            (start as i32, (start + word.len()) as i32)
        };
        let (start, end) = at("Red");
        document.format("color:#d93025", text, start, end);
        let (start, end) = at("big");
        document.format("size:huge", text, start, end);
        let (start, end) = at("serif");
        document.format("family:serif", text, start, end);
        let (start, end) = at("highlighted");
        document.format("highlight:#fff475", text, start, end);
        document.format("bold", text, start, end);
        let html = document.body_html().unwrap();
        assert_eq!(
            html,
            "<div><span style=\"color:#d93025\">Red</span> \
             <span style=\"font-size:xx-large\">big</span> \
             <span style=\"font-family:Times New Roman, Times, serif\">serif</span> \
             <span style=\"background-color:#fff475\"><strong>highlighted</strong></span> \
             plain</div>"
        );
        let reopened = reopened(&document);
        assert_eq!(reopened.styles, document.styles);
        assert_eq!(reopened.body_html().unwrap(), html);
    }

    #[test]
    fn installed_fonts_go_out_by_name_with_a_generic_family_and_reopen() {
        let text = "Comic code book";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format("family:Comic Sans MS", text, 0, 5);
        document.format("family:Fira Code", text, 6, 10);
        document.format("family:Georgia", text, 11, 15);
        let html = document.body_html().unwrap();
        assert_eq!(
            html,
            "<div><span style=\"font-family:'Comic Sans MS', sans-serif\">Comic</span> \
             <span style=\"font-family:'Fira Code', monospace\">code</span> \
             <span style=\"font-family:'Georgia', serif\">book</span></div>"
        );
        assert_eq!(
            document.style_at(0).unwrap().family,
            FontFamily::Named("Comic Sans MS".into())
        );
        let reopened = reopened(&document);
        assert_eq!(reopened.styles, document.styles);
        assert_eq!(reopened.body_html().unwrap(), html);
    }

    #[test]
    fn font_names_the_composer_cannot_write_are_not_fonts() {
        assert_eq!(FontFamily::from_name("serif"), Some(FontFamily::Serif));
        assert_eq!(
            FontFamily::from_name("Noto Sans CJK JP"),
            Some(FontFamily::Named("Noto Sans CJK JP".into()))
        );
        for name in [
            "",
            " Arial",
            "Arial ",
            "Sans-Serif",
            "inherit",
            "Default",
            "Arial, Helvetica",
            "Bob's Font",
            "Q&A",
            "Quoted \"Font\"",
            "Back\\slash",
            "Semi;colon",
            "<b>",
            "Tab\tFont",
            &"x".repeat(101),
        ] {
            assert_eq!(FontFamily::from_name(name), None, "{name:?}");
        }
        // An unknown name leaves the text as it is.
        let mut document = RichComposeDocument::default();
        document.load("Hi", 0, 0);
        document.format("family:Arial, Helvetica", "Hi", 0, 2);
        assert_eq!(document.style_at(0).unwrap().family, FontFamily::Default);
    }

    #[test]
    fn style_attributes_escape_html_special_characters() {
        let style = CharacterStyle {
            family: FontFamily::Named("A&B \"C\" <D>".into()),
            ..CharacterStyle::default()
        };
        let mut output = String::new();
        let mut after_space = false;
        append_html_run(&mut output, "x", 0..1, 1, &style, &mut after_space);
        assert_eq!(
            output,
            "<span style=\"font-family:'A&amp;B &quot;C&quot; &lt;D&gt;', sans-serif\">x</span>"
        );
    }

    #[test]
    fn a_named_font_reopens_with_a_generic_family_the_composer_sends() {
        let comic = Some(FontFamily::Named("Comic Sans MS".into()));
        for (css, family) in [
            ("'Comic Sans MS', sans-serif", comic.clone()),
            ("\"Comic Sans MS\" , sans-serif", comic.clone()),
            ("Comic Sans MS,sans-serif", comic.clone()),
            // As sent before its name was sorted otherwise.
            ("'Comic Sans MS', serif", comic),
            ("Comic Sans MS", None),
            ("'Comic Sans MS', cursive", None),
            ("'Comic Sans MS', Arial, sans-serif", None),
            ("'Comic Sans MS\", sans-serif", None),
            ("'sans-serif', sans-serif", None),
        ] {
            assert_eq!(FontFamily::from_css(css), family, "{css}");
        }
    }

    fn assert_paragraphs(document: &RichComposeDocument, expected: &[ParagraphStyle]) {
        assert_style_coverage(document);
        let lines = paragraph::lines(document.text()).collect::<Vec<_>>();
        assert_eq!(lines.len(), expected.len());
        for ((content, after), &style) in lines.into_iter().zip(expected) {
            assert_eq!(document.paragraph_style(content.start), style);
            for run in document.style_runs() {
                if run.range.end > content.start && run.range.start < after {
                    assert_eq!(run.style.paragraph, style, "{run:?}");
                }
            }
        }
    }

    #[test]
    fn saved_directions_survive_both_sanitizers_and_stay_editable() {
        use ParagraphDirection::{Auto, Ltr, Rtl};
        let text = "می\u{200c}روم\nשלום 👩\u{200d}💻\nAda موعد\n";
        let second = text.find("שלום").unwrap() as i32;
        let third = text.find("Ada").unwrap() as i32;
        let end = text.len() as i32;
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format("direction:ltr", text, second, second);
        document.format("direction:rtl", text, third, third);
        document.format("direction:ltr", text, end, end);
        document.format("align:right", text, end, end);
        let html = document.body_html().unwrap();
        assert!(html.contains(r#"<div dir="auto">"#));
        assert!(html.contains(r#"<div dir="ltr">שלום"#));
        assert!(html.contains(r#"<div dir="rtl">Ada"#));
        for saved in [
            flectar_mail_core::mime::sanitize_html(&html),
            flectar_mail_core::signatures::sanitize_html(&html),
            html,
        ] {
            let mut reopened = RichComposeDocument::default();
            reopened.load_html(&saved, text).unwrap();
            assert_eq!(reopened.text(), text);
            assert_eq!(reopened.style_runs(), document.style_runs());
            for (at, direction) in [(0, Auto), (second, Ltr), (third, Rtl), (end, Ltr)] {
                assert_eq!(reopened.paragraph_style(at as usize).direction, direction);
            }
            assert_eq!(reopened.active_marks().align, Alignment::Right);
            reopened.insert_text("next");
            assert_eq!(reopened.active_marks().direction, Ltr);
            reopened.update_selection(0, 0);
            reopened.insert_text("Ada ");
            assert_eq!(reopened.active_marks().direction, Auto);
            let sent = reopened
                .body_html_with(HtmlPurpose::Outgoing, false, None, |_| None)
                .unwrap();
            assert!(sent.starts_with("<div>Ada می\u{200c}روم</div>"));
            assert!(!sent.contains(r#"dir="auto""#));
        }
    }

    #[test]
    fn isolated_name_leaves_the_paragraph_direction_to_the_greeting() {
        let mut document = RichComposeDocument::default();
        document
            .paste_html(
                r#"<div dir="auto"><span dir="ltr">Ada</span> مرحباً</div>"#,
                PastedLayout::Merge,
            )
            .unwrap();
        assert!(document.active_marks().auto_align_right);
        assert_eq!(
            reopened(&document)
                .body_html_with(HtmlPurpose::Outgoing, false, None, |_| None)
                .as_deref(),
            Some(r#"<div dir="rtl"><span dir="ltr">Ada</span> مرحباً</div>"#)
        );
    }

    #[test]
    fn pasted_inline_direction_spans_emphasis_and_ends_before_new_text() {
        let mut document = RichComposeDocument::default();
        document
            .paste_html(
                r#"<div dir="rtl">موعد <span dir="LTR">12:30 <b>UTC</b></span></div>"#,
                PastedLayout::Merge,
            )
            .unwrap();
        let text = "موعد 12:30 UTC";
        assert_eq!(document.text(), text);
        assert_eq!(
            document.body_html().as_deref(),
            Some(r#"<div dir="rtl">موعد <span dir="ltr">12:30 <strong>UTC</strong></span></div>"#)
        );
        let mut reopened = reopened(&document);
        assert_eq!(reopened.style_runs(), document.style_runs());
        let end = to_i32(text.len());
        reopened.update_selection(end, end);
        reopened.insert_text("!");
        assert_eq!(reopened.text(), "موعد 12:30 UTC!");
        assert_eq!(
            reopened.style_at(text.len()).unwrap().inline_direction,
            None
        );
        let at = to_i32(text.find(':').unwrap());
        reopened.update_selection(at, at);
        reopened.insert_text("0");
        assert_eq!(
            reopened.style_at(at as usize).unwrap().inline_direction,
            Some(ParagraphDirection::Ltr)
        );
    }

    #[test]
    fn saved_blocks_inherit_logical_alignment_and_restore_the_parent_after_a_list() {
        use Alignment::Left;
        use ParagraphDirection::{Auto, Ltr, Rtl};
        let html = concat!(
            "<html dir='rtl'><body style='text-align:start'>",
            "<div><span dir='ltr'>Ada</span> موعد</div>",
            "<ol style='direction:ltr'><li>שלום</li>",
            "<li dir='rtl' style='text-align:end'>Sam</li></ol>",
            "<blockquote><div>Pat</div></blockquote>",
            "<div dir='auto' style='text-align:end'>123 فارسی</div>",
            "</body></html>"
        );
        let text = "Ada موعد\n1. שלום\n2. Sam\n│ Pat\n123 فارسی";
        let mut document = RichComposeDocument::default();
        document.load_html(html, text).unwrap();
        let styles = [
            (Rtl, Alignment::Auto),
            (Ltr, Alignment::Auto),
            (Rtl, Left),
            (Rtl, Alignment::Auto),
            (Auto, Left),
        ]
        .map(|(direction, align)| ParagraphStyle { direction, align });
        assert_paragraphs(&document, &styles);
        assert_paragraphs(&reopened(&document), &styles);
        let sent = document
            .body_html_with(HtmlPurpose::Outgoing, false, None, |_| None)
            .unwrap();
        assert!(sent.contains(r#"<li dir="ltr">שלום</li>"#));
        assert!(
            sent.contains(r#"<li dir="rtl" style="text-align:left;margin-right:2.5em">Sam</li>"#)
        );
        assert!(sent.contains(r#"<blockquote><div dir="rtl">Pat</div>"#));
        assert!(sent.contains(r#"<div dir="rtl" align="left" style="text-align:left">123 فارسی"#));
    }

    #[test]
    fn a_partial_copy_and_a_signature_preserve_manual_paragraph_choices() {
        let text = "Hello Ada\nموعد";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format("direction:rtl", text, 0, 0);
        let end = text.len() as i32;
        document.format("direction:ltr", text, end, end);
        document.update_selection(6, end);
        let (html, plain) = document.selection_html().unwrap();
        assert_eq!(plain, "Ada\nموعد");
        let mut copy = RichComposeDocument::default();
        copy.paste_html(&html, PastedLayout::Merge).unwrap();
        assert_eq!(copy.text(), plain);
        let expected = [
            document.paragraph_style(0),
            document.paragraph_style(text.len()),
        ];
        assert_paragraphs(&copy, &expected);
        let saved = flectar_mail_core::signatures::sanitize_html(&copy.body_html().unwrap());
        let mut signature = RichComposeDocument::default();
        signature.load_signature_html(&saved);
        assert_paragraphs(&signature, &expected);
        let mut message = RichComposeDocument::default();
        message.load("Reply", 5, 5);
        message.replace_signature(None, 5, Some(&saved), false, false);
        let restored = reopened(&message);
        assert_eq!(restored.text(), "Reply\n\nAda\nموعد");
        assert_eq!(restored.paragraph_style(7), expected[0]);
        assert_eq!(restored.paragraph_style(restored.text().len()), expected[1]);
    }

    #[test]
    fn legacy_paragraphs_without_a_direction_follow_edits() {
        let mut document = RichComposeDocument::default();
        document.load_html("<div>موعد</div>", "موعد").unwrap();
        assert_eq!(document.active_marks().direction, ParagraphDirection::Auto);
        document.update_selection(0, 0);
        document.insert_text("Ada ");
        assert_eq!(document.active_marks().direction, ParagraphDirection::Auto);
        assert_eq!(document.body_html().as_deref(), Some("<div>Ada موعد</div>"));
    }

    #[test]
    fn deletion_is_logical_and_undo_restores_the_original_text_and_caret() {
        // Each cluster with what Backspace leaves of it.
        for (unit, left) in [
            ("\u{628}\u{650}\u{651}", "\u{628}\u{650}"),
            ("\u{5e9}\u{5b8}\u{5c1}", "\u{5e9}\u{5b8}"),
            ("e\u{301}", "e"),
            ("👩🏽‍💻", ""),
            ("🇪🇬", ""),
            ("\r\n", ""),
            ("ل", ""),
            ("ا", ""),
        ] {
            let source = format!("א{unit}Z");
            let normalized = if unit == "\r\n" { "\n" } else { unit };
            let text = format!("א{normalized}Z");
            let start = "א".len() as i32;
            let end = start + normalized.len() as i32;
            for (backward, anchor, cursor) in [
                (true, end, end),
                (false, start, start),
                (true, start, end),
                (false, end, start),
            ] {
                let left = if backward && anchor == cursor {
                    left
                } else {
                    ""
                };
                let after = format!("א{left}Z");
                let caret = start + left.len() as i32;
                let mut document = RichComposeDocument::default();
                document.load(&source, 0, 0);
                assert_eq!(document.text(), text);
                document.format("direction:rtl", &text, 0, end);
                document.format("bold", &text, start, end);
                document.update_selection(anchor, cursor);
                let original = document.style_runs().to_vec();
                let selection = document.delete_beside_caret(backward);
                assert_eq!(document.text(), after, "{unit:?}");
                assert_eq!(
                    selection,
                    ComposeSelection {
                        start: caret,
                        end: caret
                    }
                );
                assert_eq!(document.active_marks().direction, ParagraphDirection::Rtl);
                assert_style_coverage(&document);
                assert_eq!(
                    document.history("undo").unwrap(),
                    ComposeSelection {
                        start: anchor,
                        end: cursor
                    }
                );
                assert_eq!(document.text(), text);
                assert_eq!(document.style_runs(), original);
                document.history("redo").unwrap();
                assert_eq!(document.text(), after);
            }
        }
    }

    #[test]
    fn deletion_respects_lam_alef_diacritics_and_partial_native_selections() {
        let mut document = RichComposeDocument::default();
        document.load("لا", 2, 2);
        document.delete_beside_caret(true);
        assert_eq!(document.text(), "ا");
        document.history("undo").unwrap();
        document.delete_beside_caret(false);
        assert_eq!(document.text(), "ل");

        // Part of a letter with its marks selected stands for all of it.
        for (start, end) in [(2, 4), (4, 2)] {
            let mut document = RichComposeDocument::default();
            document.load("\u{628}\u{650}\u{651}x", start, end);
            document.delete_beside_caret(true);
            assert_eq!(document.text(), "x");
        }
        for backward in [false, true] {
            let mut empty = RichComposeDocument::default();
            empty.delete_beside_caret(backward);
            assert_eq!(empty.history("undo"), None);
        }
    }

    #[test]
    fn automatic_alignment_tracks_the_selected_paragraph_without_forcing_direction() {
        let text = "Ada\n123 موعد";
        let last = text.len() as i32;
        let mut document = RichComposeDocument::default();
        document.load(text, last, last);
        assert!(document.active_marks().auto_align_right);
        document.format("align:left", text, last, last);
        assert!(!document.active_marks().auto_align_right);
        assert_eq!(document.active_marks().direction, ParagraphDirection::Auto);
        let reversed = ComposeSelection {
            start: last,
            end: 0,
        };
        assert_eq!(document.format("direction:rtl", text, last, 0), reversed);
        assert_eq!(document.selection(), reversed);
        assert_eq!(document.active_marks().align, Alignment::Auto);
        assert!(document.active_marks().auto_align_right);
        assert_eq!(document.format("align:center", text, last, 0), reversed);
        assert_eq!(document.history("undo"), Some(reversed));
        assert_eq!(document.active_marks().direction, ParagraphDirection::Rtl);
        document.update_selection(last, last);
        assert_eq!(document.active_marks().align, Alignment::Left);
        document.format("align:auto", text, last, last);
        assert!(document.active_marks().auto_align_right);
        document.format("direction:ltr", text, last, last);
        assert!(!document.active_marks().auto_align_right);
    }

    #[test]
    fn an_empty_line_shows_the_side_of_the_paragraph_above() {
        let text = "موعد\n\n\n123\n";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let number = text.find('1').unwrap() as i32;
        let end = text.len() as i32;
        for (at, right) in [
            (0, true),
            (number - 2, true),
            (number - 1, true),
            (number, false),
            (end, false),
        ] {
            document.update_selection(at, at);
            assert_eq!(document.active_marks().auto_align_right, right, "{at}");
            assert_eq!(document.active_marks().direction, ParagraphDirection::Auto);
        }
        document.format("direction:ltr", text, number - 2, number - 2);
        document.update_selection(number - 1, number - 1);
        assert!(!document.active_marks().auto_align_right);
    }

    #[test]
    fn an_empty_text_is_on_the_side_the_interface_starts_at() {
        let mut document = RichComposeDocument::default();
        for (text, at, from_right, from_left) in [
            ("", 0, true, false),
            ("\n\nAda", 1, true, false),
            ("\n\nAda", 2, false, false),
            ("Ada\n", 4, false, false),
            ("موعد\n", 9, true, true),
        ] {
            document.load(text, at, at);
            let marks = document.active_marks();
            assert_eq!(marks.auto_aligns_right(true), from_right, "{text:?}");
            assert_eq!(marks.auto_aligns_right(false), from_left, "{text:?}");
        }
        document.load("", 0, 0);
        document.format("align:left", "", 0, 0);
        assert!(!document.active_marks().auto_aligns_right(true));
    }

    #[test]
    fn direction_and_alignment_apply_independently_to_whole_selected_paragraphs() {
        let text = "Ada\r\nموعد\u{2029}End";
        let second = text.find("موعد").unwrap() as i32;
        let third = text.find("End").unwrap() as i32;
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format("align:left", text, 1, 1);
        document.format("align:right", text, second, second);
        document.format("direction:ltr", text, second, second);
        let left = document.paragraph_style(0);
        let right = document.paragraph_style("Ada\n".len());
        assert_eq!(left.align, Alignment::Left);
        assert_eq!(right.direction, ParagraphDirection::Ltr);
        document.format("direction:rtl", text, third, 2);
        let first = ParagraphStyle {
            direction: ParagraphDirection::Rtl,
            ..left
        };
        let next = ParagraphStyle {
            direction: ParagraphDirection::Rtl,
            ..right
        };
        let auto = ParagraphStyle::default();
        assert_paragraphs(&document, &[first, next, auto]);
        assert_eq!(document.active_marks().direction, ParagraphDirection::Rtl);
        document.history("undo").unwrap();
        assert_paragraphs(&document, &[left, right, auto]);
        document.history("redo").unwrap();
        assert_paragraphs(&document, &[first, next, auto]);
        document.format("align:auto", text, 0, third);
        assert_eq!(document.active_marks().align, Alignment::Auto);
        assert_eq!(document.active_marks().direction, ParagraphDirection::Rtl);
        document.format("direction:auto", text, 0, third);
        assert_paragraphs(&document, &[auto; 3]);
        assert_eq!(document.text(), "Ada\nموعد\nEnd");
    }

    #[test]
    fn physical_alignment_follows_the_paragraph_after_normalizing_breaks() {
        for separator in ["\r\n", "\u{2029}", "\n", "\r", "\u{85}"] {
            let text = format!("Ada{separator}موعد{separator}End");
            let at = text.find("موعد").unwrap() as i32;
            let mut document = RichComposeDocument::default();
            document.load(&text, at, at);
            document.format("align:left", &text, at, at);
            let restored = reopened(&document);
            assert_eq!(restored.text(), "Ada\nموعد\nEnd");
            assert_eq!(
                restored.paragraph_style("Ada\n".len()).align,
                Alignment::Left
            );
            assert_eq!(restored.style_runs(), document.style_runs());
        }
    }

    #[test]
    fn split_inherits_both_choices_and_undoing_a_join_recovers_the_second() {
        let mut document = RichComposeDocument::default();
        let text = "Adaموعد";
        let split = "Ada\nموعد";
        document.load(text, 3, 3);
        document.format("direction:rtl", text, 3, 3);
        document.format("align:left", text, 3, 3);
        let first = document.paragraph_style(0);
        document.synchronize_key_edit(split, 4, 4, "\n");
        assert_paragraphs(&document, &[first, first]);
        document.history("undo").unwrap();
        assert_paragraphs(&document, &[first]);
        document.history("redo").unwrap();
        document.format("direction:ltr", split, 4, 4);
        document.format("align:center", split, 4, 4);
        let second = document.paragraph_style(4);
        document.synchronize_key_edit(text, 3, 3, "");
        assert_paragraphs(&document, &[first]);
        document.history("undo").unwrap();
        assert_paragraphs(&document, &[first, second]);
        document.history("redo").unwrap();
        assert_paragraphs(&document, &[first]);
    }

    #[test]
    fn enter_before_a_break_keeps_the_new_paragraph_on_the_typing_side() {
        for marker in ["", "• ", QUOTE_MARKER] {
            let first = format!("{marker}Ada");
            let original = format!("{first}\nNext");
            let end = first.len() as i32;
            let mut document = RichComposeDocument::default();
            document.load(&original, end, end);
            document.format("direction:rtl", &original, end, end);
            let style = document.paragraph_style(0);
            let typed = format!("{first}\n\nNext");
            document.synchronize_key_edit(&typed, end + 1, end + 1, "\n");
            assert_eq!(document.text(), format!("{first}\n{marker}\nNext"));
            assert_paragraphs(&document, &[style, style, ParagraphStyle::default()]);
            document.history("undo").unwrap();
            assert_eq!(document.text(), original);
            assert_paragraphs(&document, &[style, ParagraphStyle::default()]);
        }
    }

    #[test]
    fn what_is_pasted_at_the_start_of_a_line_leaves_the_line_as_it_was() {
        let rtl = ParagraphStyle {
            direction: ParagraphDirection::Rtl,
            align: Alignment::Center,
        };
        let ltr = ParagraphStyle {
            direction: ParagraphDirection::Ltr,
            ..ParagraphStyle::default()
        };
        let plain = ParagraphStyle::default();
        let mixed = ParagraphStyle {
            direction: ParagraphDirection::Ltr,
            ..rtl
        };
        let pasted = |text: &str, at: i32, html: &str| {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            document.format("direction:rtl", text, 0, 0);
            document.format("align:center", text, 0, 0);
            document.update_selection(at, at);
            document.paste_html(html, PastedLayout::Merge).unwrap();
            document
        };
        let one = "<span>Hi,</span>";
        let ltr_one = "<div dir=ltr>Hi,</div>";
        let two = "<div dir=ltr>One</div><div>Two</div>";
        for (text, at, html, expected, styles) in [
            ("Ada שלום", 0, one, "Hi,Ada שלום", vec![rtl]),
            ("Ada שלום", 0, ltr_one, "Hi,Ada שלום", vec![rtl]),
            ("Ada שלום", 0, two, "One\nTwoAda שלום", vec![ltr, rtl]),
            ("Ada שלום", 3, two, "AdaOne\nTwo שלום", vec![rtl, rtl]),
            // The end of a line has nothing after it to keep.
            ("Ada", 3, two, "AdaOne\nTwo", vec![rtl, plain]),
            // An empty line gives its settings to text that names none.
            ("", 0, one, "Hi,", vec![rtl]),
            ("", 0, two, "One\nTwo", vec![mixed, rtl]),
            ("\nBye", 0, one, "Hi,\nBye", vec![rtl, plain]),
        ] {
            let mut document = pasted(text, at, html);
            assert_eq!(document.text(), expected, "{text:?} {html}");
            assert_paragraphs(&document, &styles);
            document.history("undo").unwrap();
            assert_eq!(document.text(), text);
            assert_eq!(document.paragraph_style(0), rtl);
            document.history("redo").unwrap();
            assert_paragraphs(&document, &styles);
        }
    }

    #[test]
    fn a_first_line_keeps_its_settings_when_a_signature_goes_in_below_it() {
        let chosen = ParagraphStyle {
            direction: ParagraphDirection::Rtl,
            align: Alignment::Left,
        };
        for text in ["", "Ada", "\n"] {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            document.format("direction:rtl", text, 0, 0);
            document.format("align:left", text, 0, 0);
            let at = text.trim_end().len();
            let (_, block) =
                document.replace_signature(None, at, Some("<div>Pat</div>"), false, true);
            assert_eq!(document.paragraph_style(0), chosen, "{text:?}");
            let name = document.text().find("Pat").unwrap();
            assert_eq!(document.paragraph_style(name), ParagraphStyle::default());
            document.replace_signature(
                block.as_deref(),
                at,
                Some("<div dir=ltr>Sam</div>"),
                false,
                true,
            );
            assert_eq!(document.paragraph_style(0), chosen, "{text:?}");
            // The original goes in as text to edit in the same way.
            document.replace_unformatted(at..at, "\n\n> Hello", at);
            assert_eq!(document.paragraph_style(0), chosen, "{text:?}");
        }
    }

    #[test]
    fn deleting_an_empty_paragraph_leaves_the_one_below_as_it_was() {
        let rtl = ParagraphStyle {
            direction: ParagraphDirection::Rtl,
            ..ParagraphStyle::default()
        };
        let centered = ParagraphStyle {
            align: Alignment::Center,
            ..ParagraphStyle::default()
        };
        let plain = ParagraphStyle::default();
        // The line above, the empty one and the one below it, with or without text.
        for (below, above) in [(centered, plain), (plain, rtl), (rtl, centered)] {
            for title in ["Title", "", "\n"] {
                let text = format!("Ada\n\n{title}");
                let (empty, last) = (4, 5);
                // Backspace at the start of the line below, and Delete in the empty one.
                for (backward, caret) in [(true, last), (false, empty)] {
                    let mut document = RichComposeDocument::default();
                    document.load(&text, 0, 0);
                    for (at, style) in [(empty, above), (last, below)] {
                        let direction = format!("direction:{}", style.direction.name());
                        document.format(&direction, &text, at, at);
                        document.format(&format!("align:{}", style.align.name()), &text, at, at);
                    }
                    let mut expected = vec![plain, above, below];
                    if title == "\n" {
                        expected.push(document.paragraph_style(6));
                    }
                    assert_paragraphs(&document, &expected);
                    document.update_selection(caret, caret);
                    document.delete_beside_caret(backward);
                    assert_eq!(document.text(), format!("Ada\n{title}"));
                    let mut joined = expected.clone();
                    joined.remove(1);
                    assert_paragraphs(&document, &joined);
                    document.history("undo").unwrap();
                    assert_paragraphs(&document, &expected);
                    document.history("redo").unwrap();
                    assert_paragraphs(&document, &joined);
                }
            }
        }
    }

    #[test]
    fn empty_paragraph_choices_survive_typing_caret_moves_and_history() {
        for text in ["", "Ada\n"] {
            let mut document = RichComposeDocument::default();
            let end = text.len() as i32;
            document.load(text, end, end);
            document.format("direction:rtl", text, end, end);
            document.format("align:left", text, end, end);
            let expected = ParagraphStyle {
                direction: ParagraphDirection::Rtl,
                align: Alignment::Left,
            };
            document.update_selection(0, 0);
            document.update_selection(end, end);
            assert_eq!(document.typing_style().paragraph, expected);
            document.format("bold", text, end, end);
            document.insert_text("A");
            assert_eq!(document.style_at(text.len()).unwrap().paragraph, expected);
            assert!(document.active_marks().bold);
            document.history("undo").unwrap();
            assert_eq!(document.text(), text);
            assert_eq!(document.typing_style().paragraph, expected);
            document.history("undo").unwrap();
            assert_eq!(document.active_marks().direction, ParagraphDirection::Rtl);
            assert_eq!(document.active_marks().align, Alignment::Auto);
            document.history("undo").unwrap();
            assert_eq!(document.active_marks().direction, ParagraphDirection::Auto);
            for _ in 0..3 {
                document.history("redo").unwrap();
            }
            assert_eq!(document.paragraph_style(text.len()), expected);
            assert!(document.active_marks().bold);
        }
    }

    #[test]
    fn lists_and_quotes_keep_paragraphs_when_continued_cleared_and_removed() {
        for (command, marker, next) in [
            ("bullet", "• ", "• "),
            ("number", "1. ", "2. "),
            ("quote", QUOTE_MARKER, QUOTE_MARKER),
        ] {
            let mut document = RichComposeDocument::default();
            document.load("Ada", 0, 3);
            document.format("direction:rtl", "Ada", 0, 3);
            document.format("align:left", "Ada", 0, 3);
            document.format("bold", "Ada", 0, 3);
            document.format(command, "Ada", 0, 3);
            let first = format!("{marker}Ada");
            assert_eq!(document.text(), first);
            let style = ParagraphStyle {
                direction: ParagraphDirection::Rtl,
                align: Alignment::Left,
            };
            assert_paragraphs(&document, &[style]);
            let end = first.len() as i32;
            document.update_selection(end, end);
            document.synchronize_key_edit(&format!("{first}\n"), end + 1, end + 1, "\n");
            let continued = format!("{first}\n{next}");
            assert_eq!(document.text(), continued);
            assert_paragraphs(&document, &[style; 2]);
            assert_eq!(document.typing_style().paragraph, style);
            assert!(document.active_marks().bold);
            let end = continued.len() as i32;
            document.format("direction:ltr", &continued, end, end);
            let second = ParagraphStyle {
                direction: ParagraphDirection::Ltr,
                ..style
            };
            document.synchronize_key_edit(&format!("{continued}\n"), end + 1, end + 1, "\n");
            assert_eq!(document.text(), format!("{first}\n"));
            assert_paragraphs(&document, &[style, second]);
            document.history("undo").unwrap();
            assert_paragraphs(&document, &[style, second]);
            document.format("clear", &continued, 0, end);
            document.format(command, &continued, 0, end);
            assert_eq!(document.text(), "Ada\n");
            assert_paragraphs(&document, &[style, second]);
        }
    }

    #[test]
    fn auto_follows_first_strong_text_while_a_manual_choice_stays_fixed() {
        let mut document = RichComposeDocument::default();
        document.load("123 Ada موعد", 0, 0);
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>123 Ada موعد</div>")
        );
        let text = "123 موعد";
        document.synchronize(text, 4, 4);
        assert_eq!(document.active_marks().direction, ParagraphDirection::Auto);
        assert_eq!(
            document.body_html().as_deref(),
            Some(r#"<div dir="auto">123 موعد</div>"#)
        );
        document.format("direction:ltr", text, 0, 0);
        assert_eq!(
            document.body_html().as_deref(),
            Some(r#"<div dir="ltr">123 موعد</div>"#)
        );
        document.format("direction:auto", text, 0, 0);
        document.format("align:left", text, 0, 0);
        let html = r#"<div dir="auto" align="left" style="text-align:left">123 موعد</div>"#;
        assert_eq!(document.body_html().as_deref(), Some(html));
        assert_eq!(
            reopened(&document).paragraph_style(0).align,
            Alignment::Left
        );
        document.format("direction:rtl", text, 0, 0);
        document.synchronize("123 Ada", 7, 7);
        assert_eq!(document.active_marks().direction, ParagraphDirection::Rtl);
        assert!(
            document
                .body_html()
                .unwrap()
                .starts_with(r#"<div dir="rtl" align="left""#)
        );
    }

    #[test]
    fn a_paragraph_keeps_its_alignment_through_typing_and_reopening() {
        let mut document = RichComposeDocument::default();
        document.load("Title", 5, 5);
        document.format("align:center", "Title", 5, 5);
        assert_eq!(document.active_marks().align, Alignment::Center);
        // Enter at the end goes on centered, as in a word processor, and so does what's
        // typed there.
        document.synchronize_key_edit("Title\n", 6, 6, "\n");
        assert_eq!(document.active_marks().align, Alignment::Center);
        document.synchronize_key_edit("Title\nSub", 9, 9, "");
        let centered = "<div align=\"center\" style=\"text-align:center\">";
        assert_eq!(
            document.body_html().unwrap(),
            format!("{centered}Title</div>{centered}Sub</div>")
        );
        let reopened = reopened(&document);
        assert_eq!(reopened.paragraph_style(6).align, Alignment::Center);
        assert_eq!(reopened.body_html(), document.body_html());

        // Undo takes the alignment back with the rest of the edit.
        document.format("align:right", "Title\nSub", 0, 0);
        assert_eq!(document.paragraph_style(0).align, Alignment::Right);
        document.history("undo").unwrap();
        assert_eq!(document.paragraph_style(0).align, Alignment::Center);
    }

    #[test]
    fn joined_paragraphs_take_the_first_ones_alignment() {
        let mut document = RichComposeDocument::default();
        document.load("Left\nCentered", 0, 0);
        document.format("align:center", "Left\nCentered", 6, 6);
        assert_eq!(document.paragraph_style(5).align, Alignment::Center);
        assert_eq!(document.paragraph_style(0).align, Alignment::Auto);
        // Backspace at the start of the second paragraph joins it to the first.
        document.synchronize_key_edit("LeftCentered", 4, 4, "");
        assert!(
            document
                .styles
                .iter()
                .all(|run| run.style.paragraph.align == Alignment::Auto)
        );
        assert_eq!(
            document.body_html().as_deref(),
            Some("<div>LeftCentered</div>")
        );
        assert_style_coverage(&document);
    }

    #[test]
    fn lists_keep_their_paragraphs_alignment() {
        let text = "One\nTwo";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format("align:right", text, 0, text.len() as i32);
        document.format("bullet", text, 0, text.len() as i32);
        assert_eq!(document.text(), "• One\n• Two");
        assert_eq!(
            document.body_html().as_deref(),
            Some(
                "<ul><li style=\"text-align:right\">One</li>\
                 <li style=\"text-align:right\">Two</li></ul>"
            )
        );
        let reopened = reopened(&document);
        assert_eq!(reopened.body_html(), document.body_html());
        assert_style_coverage(&document);
    }

    #[test]
    fn removing_formatting_keeps_links_and_alignment() {
        let text = "See https://example.org now";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let all = text.len() as i32;
        for kind in [
            "bold",
            "color:#d93025",
            "highlight:#fff475",
            "size:large",
            "family:monospace",
            "align:center",
        ] {
            document.format(kind, text, 0, all);
        }
        document.format("clear", text, 0, all);
        assert_eq!(
            document.body_html().as_deref(),
            Some(
                "<div align=\"center\" style=\"text-align:center\">See \
                 <a href=\"https://example.org\">https://example.org</a> now</div>"
            )
        );
        document.history("undo").unwrap();
        assert!(
            document
                .body_html()
                .unwrap()
                .contains("font-family:Courier New")
        );
    }

    #[test]
    fn the_toolbar_shows_what_the_whole_selection_shares() {
        let text = "ab cd";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format("color:#1a73e8", text, 0, 5);
        document.format("size:large", text, 0, 2);
        document.update_selection(0, 5);
        let active = document.active_marks();
        assert_eq!(active.color, Some(Some(0x1a73e8)));
        assert_eq!(active.highlight, Some(None));
        assert_eq!(active.size, None);
        assert_eq!(active.family, Some(FontFamily::Default));
        document.update_selection(1, 1);
        assert_eq!(document.active_marks().size, Some(TextSize::Large));
        // At a caret, the next characters' style can change before they're typed.
        document.update_selection(5, 5);
        document.format("color:none", text, 5, 5);
        assert_eq!(document.active_marks().color, Some(None));
        // Text in several colors shares none.
        document.format("color:#cc0000", text, 0, 2);
        document.update_selection(0, 5);
        assert_eq!(document.active_marks().color, None);
    }

    #[test]
    fn messages_start_in_the_default_text_style() {
        let mut document = RichComposeDocument::default();
        document.set_base_style(FontFamily::Serif, TextSize::Large);
        document.load("", 0, 0);
        assert_eq!(document.active_marks().family, Some(FontFamily::Serif));
        document.synchronize_key_edit("Hi", 2, 2, "i");
        assert_eq!(
            document.body_html().unwrap(),
            "<div><span style=\"font-size:x-large;font-family:Times New Roman, Times, serif\">Hi</span></div>"
        );

        // Text a new message opens with, such as a signature, starts in it too.
        let mut document = RichComposeDocument::default();
        document.set_base_style(FontFamily::Monospace, TextSize::Normal);
        document.load("\n\n-- \nAlex", 0, 0);
        assert!(
            document
                .styles
                .iter()
                .all(|run| run.style.family == FontFamily::Monospace)
        );
        assert_eq!(document.active_marks().family, Some(FontFamily::Monospace));
    }

    #[test]
    fn removing_formatting_returns_to_the_default_text_style() {
        let mut document = RichComposeDocument::default();
        document.set_base_style(FontFamily::Monospace, TextSize::Small);
        document.load("abc", 3, 3);
        for command in ["bold", "color:#cc0000", "size:huge", "family:serif"] {
            document.format(command, "abc", 0, 3);
        }
        document.format("clear", "abc", 0, 3);
        let [run] = &document.styles[..] else {
            panic!("one run expected, got {:?}", document.styles);
        };
        assert_eq!(run.style, document.base);
    }

    #[test]
    fn enter_at_the_end_goes_on_in_the_text_style_but_not_its_link() {
        let mut document = RichComposeDocument::default();
        document.load("Big", 3, 3);
        document.format("size:huge", "Big", 0, 3);
        document.format("color:#cc0000", "Big", 0, 3);
        document.update_selection(3, 3);
        document.synchronize_key_edit("Big\n", 4, 4, "\n");
        document.synchronize_key_edit("Big\nx", 5, 5, "x");
        let x = document.style_at(4).unwrap();
        assert_eq!((x.size, x.color), (TextSize::Huge, Some(0xcc0000)));

        let text = "See https://example.com";
        let mut document = RichComposeDocument::default();
        document.load(text, text.len() as i32, text.len() as i32);
        assert!(document.style_at(text.len() - 1).unwrap().link.is_some());
        let entered = format!("{text}\n");
        let end = entered.len() as i32;
        document.synchronize_key_edit(&entered, end, end, "\n");
        assert_eq!(document.typing_style().link, None);
    }

    #[test]
    fn list_items_type_in_their_text_style_after_plain_markers() {
        let text = "• Big";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let content = text.find("Big").unwrap();
        document.format("size:huge", text, content as i32, text.len() as i32);
        // Right after the marker, typing goes on in the item's text.
        document.update_selection(content as i32, content as i32);
        assert_eq!(document.active_marks().size, Some(TextSize::Huge));

        // Enter continues the list. The new marker is plain, as readers show markers, and
        // what's typed after it goes on in the item's style.
        let end = text.len() as i32;
        document.update_selection(end, end);
        document.synchronize_key_edit("• Big\n", end + 1, end + 1, "\n");
        assert_eq!(document.text(), "• Big\n• ");
        let marker = document.text().rfind('•').unwrap();
        assert_eq!(document.style_at(marker).unwrap().size, TextSize::Normal);
        assert_eq!(document.active_marks().size, Some(TextSize::Huge));
        let typed = format!("{}x", document.text());
        let caret = typed.len() as i32;
        document.synchronize_key_edit(&typed, caret, caret, "x");
        assert_eq!(
            document.style_at(typed.len() - 1).unwrap().size,
            TextSize::Huge
        );
        assert_eq!(
            document.body_html().unwrap(),
            "<ul><li><span style=\"font-size:xx-large\">Big</span></li>\
             <li><span style=\"font-size:xx-large\">x</span></li></ul>"
        );
    }

    #[test]
    fn pasting_html_replaces_the_selection_as_one_undoable_edit() {
        let mut document = RichComposeDocument::default();
        document.load("Hello world", 0, 0);
        document.update_selection(6, 11);
        let selection = document
            .paste_html(
                "<b>there</b> <span style=\"color:#cc0000\">friend</span>",
                PastedLayout::Merge,
            )
            .unwrap();
        assert_eq!(document.text(), "Hello there friend");
        assert_eq!(selection, ComposeSelection { start: 18, end: 18 });
        assert_eq!(document.style_at(6).unwrap().marks, BOLD);
        assert_eq!(document.style_at(12).unwrap().color, Some(0xcc0000));
        assert_eq!(document.style_at(0).unwrap().marks, 0);
        document.history("undo").unwrap();
        assert_eq!(document.text(), "Hello world");
        // HTML without text leaves the plain text to paste.
        assert!(
            document
                .paste_html(
                    "<img src=\"https://example.com/a.png\">",
                    PastedLayout::Merge
                )
                .is_none()
        );
    }

    #[test]
    fn html_from_other_apps_pastes_as_a_browser_shows_it() {
        // Markup laid out on lines of its own, which only the composer's own copies aren't.
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document
            .paste_html(
                "<div>\n  Hello\n  <b>there</b>\n</div>\n<div>again</div>",
                PastedLayout::Merge,
            )
            .unwrap();
        assert_eq!(document.text(), "Hello there\nagain");
        assert_eq!(document.style_at(6).unwrap().marks, BOLD);
    }

    #[test]
    fn a_pasted_list_marker_stays_only_where_a_line_starts() {
        let list = "<ul><li>first</li><li>second</li></ul>";
        let mut document = RichComposeDocument::default();
        document.load("Items: ", 7, 7);
        document.paste_html(list, PastedLayout::Merge).unwrap();
        assert_eq!(document.text(), "Items: first\n• second");

        let mut document = RichComposeDocument::default();
        document.load("Items:\n", 7, 7);
        document.paste_html(list, PastedLayout::Merge).unwrap();
        assert_eq!(document.text(), "Items:\n• first\n• second");
    }

    #[test]
    fn copied_text_pastes_back_as_it_was() {
        let text = "Title\nRed huge words\n• item\nEnd";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let at = |word: &str| {
            let start = text.find(word).unwrap();
            (start as i32, (start + word.len()) as i32)
        };
        let (start, end) = at("Title");
        document.format("align:center", text, start, end);
        let (start, end) = at("Red huge words");
        document.format("color:#cc0000", text, start, end);
        document.format("size:huge", text, start, end);
        let (start, end) = at("item");
        document.format("bold", text, start, end);
        document.update_selection(0, text.len() as i32);
        let (html, plain) = document.selection_html().unwrap();
        assert_eq!(plain, text);

        let mut pasted = RichComposeDocument::default();
        pasted.load("", 0, 0);
        pasted.paste_html(&html, PastedLayout::Merge).unwrap();
        assert_eq!(pasted.text(), text);
        assert_eq!(pasted.styles, document.styles);

        // Part of a line copies as just that part, without what the line is.
        for (part, expected) in [
            (
                "huge words",
                r#"<span style="color:#cc0000;font-size:xx-large">huge words</span>"#,
            ),
            (
                "Title",
                r#"<div align="center" style="text-align:center">Title</div>"#,
            ),
            ("itl", "itl"),
            ("End", "End"),
            ("ite", "<strong>ite</strong>"),
        ] {
            let (start, end) = at(part);
            document.update_selection(start, end);
            let (html, plain) = document.selection_html().unwrap();
            assert_eq!(plain, part);
            assert_eq!(html, format!("{COPIED_MARK}{expected}"));

            let mut pasted = RichComposeDocument::default();
            pasted.load("Dear Ada", 5, 5);
            pasted.paste_html(&html, PastedLayout::Merge).unwrap();
            assert_eq!(pasted.text(), format!("Dear {part}Ada"));
        }
        document.update_selection(3, 3);
        assert!(document.selection_html().is_none());
    }

    #[test]
    fn pasted_words_take_the_format_of_their_line() {
        let text = "One two\n• One two\n\t3. One two\n│ One two\nOne two";
        let lines = ["One", "• One", "3. One", "│ One"];
        for format in ["align:center", "direction:rtl", "heading:2"] {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            document.format(format, text, 0, text.len() as i32);
            let before = document.styles.clone();
            for line in lines {
                let start = text.find(line).unwrap() + line.len() - "One".len();
                let at = |part: Range<usize>| {
                    let (from, to) = (start + part.start, start + part.end);
                    (from as i32, to as i32)
                };
                // All of the line's words over themselves, and a part of them over that part.
                for part in [0..7, 0..3, 4..7] {
                    let (from, to) = at(part);
                    document.update_selection(from, to);
                    let (html, _) = document.selection_html().unwrap();
                    document.paste_html(&html, PastedLayout::Merge).unwrap();
                    assert_eq!(document.text(), text);
                    assert_eq!(document.styles, before, "{line}, {format}");
                }
                // Words from elsewhere, and from a line without a format, over all of them.
                let copied = format!("{COPIED_MARK}<div>One two</div>");
                for html in ["<b>One</b> two", &copied] {
                    let (from, to) = at(0..7);
                    document.update_selection(from, to);
                    document.paste_html(html, PastedLayout::Merge).unwrap();
                    assert_eq!(document.text(), text);
                    let style = |styles: &[ComposeStyleRun]| {
                        let run = styles.iter().find(|run| run.range.contains(&start));
                        run.map(|run| (run.style.paragraph, run.style.heading))
                    };
                    assert_eq!(style(&document.styles), style(&before), "{line}, {format}");
                    document.history("undo").unwrap();
                }
            }
        }
        // Words with a format of their own keep that, and take the rest.
        let mut document = RichComposeDocument::default();
        document.load("Title", 0, 0);
        document.format("align:center", "Title", 0, 5);
        document.format("heading:2", "Title", 0, 5);
        for (html, align, direction) in [
            (
                "<p dir=\"ltr\">Title</p>",
                Alignment::Center,
                ParagraphDirection::Ltr,
            ),
            (
                "<p style=\"text-align:right\">Title</p>",
                Alignment::Right,
                ParagraphDirection::Auto,
            ),
        ] {
            document.update_selection(0, 5);
            document.paste_html(html, PastedLayout::Merge).unwrap();
            let expected = ParagraphStyle { direction, align };
            assert_eq!(document.paragraph_style(0), expected, "{html}");
            assert_eq!(document.paragraph_heading(0), 2, "{html}");
            document.history("undo").unwrap();
        }
    }

    #[test]
    fn text_after_a_change_keeps_its_format() {
        let title = (2, Alignment::Center);
        let body = (0, Alignment::Auto);
        let after = |range: Range<i32>, change: &dyn Fn(&mut RichComposeDocument)| {
            let text = "Title\nBody line";
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            document.format("heading:2", text, 0, 5);
            document.format("align:center", text, 0, 5);
            document.update_selection(range.start, range.start);
            document.update_selection(range.start, range.end);
            change(&mut document);
            let mut lines = Vec::new();
            let mut start = 0;
            for line in document.text().split('\n') {
                let align = document.paragraph_style(start).align;
                lines.push((line.to_owned(), (document.paragraph_heading(start), align)));
                start += line.len() + 1;
            }
            lines
        };
        let line = |text: &str, format| (text.to_owned(), format);
        let heading = format!("{COPIED_MARK}<h1 style=\"margin:0\">T</h1>");
        for (range, html, first) in [
            (
                0..0,
                "<p dir=\"ltr\">New</p>",
                vec![line("NewTitle", title)],
            ),
            (0..1, &heading, vec![line("Title", title)]),
            (
                0..0,
                "<div>One</div><div>Two</div>",
                vec![line("One", body), line("TwoTitle", title)],
            ),
            (
                2..2,
                "<div>One</div><div>Two</div>",
                vec![line("TiOne", title), line("Twotle", title)],
            ),
        ] {
            let lines = after(range, &|document| {
                document.paste_html(html, PastedLayout::Merge).unwrap();
            });
            let expected = [first, vec![line("Body line", body)]].concat();
            assert_eq!(lines, expected, "{html}");
        }
        // None of the first line is left, so it is the one below, and else the first.
        for (range, expected) in [
            (0..11, line("Newline", body)),
            (1..11, line("TNewline", title)),
        ] {
            let pasted = after(range.clone(), &|document| {
                document.paste_html("New", PastedLayout::Merge).unwrap();
            });
            let typed = after(range, &|document| {
                document.insert_text("New");
            });
            assert_eq!([pasted, typed], [[expected.clone()], [expected]]);
        }
        // Behind a line break it is always the one below.
        for (start, first) in [
            (0, line("", title)),
            (1, line("T", title)),
            (5, line("Title", title)),
        ] {
            let broken = after(start..11, &|document| {
                document.insert_text("\n");
            });
            assert_eq!(broken, [first, line("line", body)]);
        }
        let two = "<div>One</div><div>Two</div>";
        let pasted = after(1..11, &|document| {
            document.paste_html(two, PastedLayout::Merge).unwrap();
        });
        assert_eq!(pasted, [line("TOne", title), line("Twoline", body)]);
        // A quote's marker isn't text of its line.
        let text = "│ Title\nBody line";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format("heading:2", text, 0, 5);
        document.update_selection(4, 15);
        document.paste_html("New", PastedLayout::Merge).unwrap();
        assert_eq!(document.text(), "│ Newline");
        assert_eq!(document.paragraph_heading(0), 0);
    }

    /// A PNG `width` by `height` in one color, as a pasted screenshot might be.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            width,
            height,
            image::Rgba([220, 40, 30, 255]),
        ))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
        bytes
    }

    #[test]
    fn images_go_out_as_img_tags_and_reopen() {
        let mut document = RichComposeDocument::default();
        document.load("Before after", 7, 7);
        let image = InlineImage::from_file_bytes(png(40, 20), "Q3 \"chart\"").unwrap();
        assert_eq!(
            (image.mime_type, image.width, image.height),
            ("image/png", 40, 20)
        );
        document.insert_image(image);
        assert_eq!(document.text(), "Before \u{fffc}after");
        let html = document.body_html().unwrap();
        assert!(
            html.starts_with("<div>Before <img src=\"data:image/png;base64,"),
            "{html}"
        );
        assert!(
            html.ends_with(
                "\" alt=\"Q3 &quot;chart&quot;\" width=\"40\" height=\"20\" \
                 style=\"width:40px;max-width:100%;height:auto\">after</div>"
            ),
            "{html}"
        );
        let reopened = reopened(&document);
        assert_eq!(reopened.text(), document.text());
        assert_eq!(reopened.body_html().unwrap(), html);
        let image = reopened.images().next().unwrap();
        assert_eq!(
            (image.width, image.height, &*image.alt),
            (40, 20, "Q3 \"chart\"")
        );

        // Plain text names the image in its place.
        assert_eq!(
            document.text_with_image_descriptions(),
            "Before [image: Q3 \"chart\"]after"
        );
        // Files that aren't images, and images in formats mail doesn't show, aren't taken.
        assert!(InlineImage::from_file_bytes(b"not an image".to_vec(), "").is_none());
    }

    #[test]
    fn plain_text_writes_out_link_addresses_and_names_pictures() {
        let text = "See the plan, write to ana@example.org or go to example.org/a.";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let at = |part: &str| {
            let start = text.find(part).unwrap() as i32;
            (start, start + part.len() as i32)
        };
        let (start, end) = at("the plan");
        document.set_link("https://example.org/plan", text, start, end);
        let (start, end) = at("ana@example.org");
        document.set_link("mailto:ana@example.org", text, start, end);
        let (start, end) = at("example.org/a");
        document.set_link("https://example.org/a/", text, start, end);
        // A link partly bold is still one link.
        let (start, _) = at("plan");
        document.format("bold", text, start, start + 4);
        document.update_selection(0, 0);
        document.insert_image(InlineImage::from_file_bytes(png(4, 4), "Map").unwrap());
        assert_eq!(
            document.plain_text(),
            "[image: Map]See the plan <https://example.org/plan>, write to ana@example.org or \
             go to example.org/a."
        );
    }

    #[test]
    fn a_revision_changes_only_the_words_that_differ() {
        let text = "Hi Ana, teh plan is redy. Thanks";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let at = |needle: &str| text.find(needle).unwrap() as i32;
        document.format("bold", text, at("plan"), at("plan") + 4);
        document.set_link("https://example.org/plan", text, at("teh"), at("plan") + 4);
        let end = text.len();
        let revised = "Hi Ana, the plan is ready. Thanks!";
        let selection = document.revise(0..end, revised, false).unwrap();
        assert_eq!(document.text(), revised);
        assert_eq!(selection.start, revised.len() as i32);
        assert_eq!(selection.end, revised.len() as i32);
        // "the" took the link of "teh", "plan" kept its bold and link, and
        // the new "!" took no link.
        let link = Some("https://example.org/plan".to_owned());
        let runs: Vec<_> = document
            .styles
            .iter()
            .map(|run| {
                let link = run.style.link.as_deref().map(str::to_owned);
                (run.range.clone(), run.style.marks, link)
            })
            .collect();
        assert_eq!(
            runs,
            [
                (0..8, 0, None),
                (8..12, 0, link.clone()),
                (12..16, BOLD, link),
                (16..34, 0, None)
            ]
        );
        assert_style_coverage(&document);
        // One undo takes it all back.
        document.history("undo").unwrap();
        assert_eq!(document.text(), text);
        assert_eq!(document.revise(0..end, text, true), None);
    }

    #[test]
    fn a_revision_keeps_pictures_and_selects_what_it_changed() {
        let mut document = RichComposeDocument::default();
        document.load("See the mapp below\n", 0, 0);
        let end = document.text().len() as i32;
        document.update_selection(end, end);
        document.insert_image(InlineImage::from_file_bytes(png(4, 4), "Map").unwrap());
        let text = document.text().to_owned();
        let range = 4..text.len();
        // The model dropped the picture and its line: it stays, on its line.
        let selection = document
            .revise(range.clone(), "the map below.", true)
            .unwrap();
        assert_eq!(document.text(), "See the map below.\n\u{fffc}");
        assert_eq!(
            (selection.start, selection.end),
            (4, document.text().len() as i32)
        );
        assert_eq!(document.images().count(), 1);
        assert_style_coverage(&document);
        // A placeholder the model made up makes no picture.
        document.history("undo").unwrap();
        document
            .revise(range, "the \u{fffc}map below\n\u{fffc}", false)
            .unwrap();
        assert_eq!(document.text(), "See the map below\n\u{fffc}");
        assert_eq!(document.images().count(), 1);
        assert_style_coverage(&document);
    }

    #[test]
    fn a_copied_empty_final_paragraph_keeps_its_direction_only_at_the_end() {
        use ParagraphDirection::{Auto, Ltr, Rtl};
        for text in ["Ada\n", "\n"] {
            let mut original = RichComposeDocument::default();
            let end = text.len() as i32;
            original.load(text, 0, 0);
            original.format("direction:ltr", text, 0, 0);
            original.format("direction:rtl", text, end, end);
            original.update_selection(0, end);
            let (html, plain) = original.selection_html().unwrap();
            assert_eq!(plain, text);

            let mut pasted = RichComposeDocument::default();
            pasted.paste_html(&html, PastedLayout::Merge).unwrap();
            assert_eq!(pasted.text(), text);
            assert_eq!(pasted.paragraph_style(0).direction, Ltr);
            assert_eq!(pasted.active_marks().direction, Rtl);
            pasted.history("undo").unwrap();
            assert_eq!(pasted.text(), "");
            assert_eq!(pasted.active_marks().direction, Auto);
            pasted.history("redo").unwrap();
            assert_eq!(pasted.active_marks().direction, Rtl);
            pasted.insert_text("next");
            assert_eq!(pasted.active_marks().direction, Rtl);

            let mut existing = RichComposeDocument::default();
            existing.load("next", 0, 0);
            assert_eq!(existing.active_marks().direction, Auto);
            existing.paste_html(&html, PastedLayout::Merge).unwrap();
            assert_eq!(existing.text(), format!("{text}next"));
            assert_eq!(existing.active_marks().direction, Auto);
            assert_eq!(existing.paragraph_style(text.len()).direction, Auto);
        }
    }

    #[test]
    fn whitespace_only_paragraphs_reopen_with_their_own_direction() {
        for (text, at) in [("  ", 0), ("\t", 0), ("Ada\r\n  ", 5), (" \n\n", 0)] {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            document.format("direction:rtl", text, at as i32, at as i32);
            let restored = reopened(&document);
            assert_eq!(restored.text(), text.replace("\r\n", "\n"));
            assert_style_coverage(&restored);
            assert_eq!(
                restored
                    .paragraph_style(text[..at].replace("\r\n", "\n").len())
                    .direction,
                ParagraphDirection::Rtl
            );
        }
    }

    #[test]
    fn an_empty_paragraph_can_reopen_formatted_and_be_made_plain() {
        for text in ["", "Ada\n"] {
            let mut document = RichComposeDocument::default();
            let end = text.len() as i32;
            document.load(text, end, end);
            document.format("direction:rtl", text, end, end);
            let mut restored = reopened(&document);
            assert_eq!(restored.active_marks().direction, ParagraphDirection::Rtl);
            restored.make_plain().unwrap();
            assert_eq!(restored.text(), text);
            assert_eq!(restored.active_marks().direction, ParagraphDirection::Auto);
            assert_eq!(restored.make_plain(), None);
            restored.history("undo").unwrap();
            assert_eq!(restored.active_marks().direction, ParagraphDirection::Rtl);
        }
    }

    #[test]
    fn both_message_parts_keep_joiners_without_editor_or_display_characters() {
        let text = "می\u{200c}روم 👩\u{200d}💻";
        let mut document = RichComposeDocument::default();
        let end = text.len() as i32;
        document.load(text, end, end);
        document.insert_image(InlineImage::from_file_bytes(png(4, 4), "Chart").unwrap());
        let plain = document.plain_text();
        assert_eq!(plain, format!("{text}[image: Chart]"));
        for purpose in [HtmlPurpose::Editable, HtmlPurpose::Outgoing] {
            let html = document
                .body_html_with(purpose, false, None, |_| None)
                .unwrap();
            assert!(html.contains(text));
            assert!(html.contains("<img "));
            for part in [&plain, &html] {
                assert!(!part.contains([
                    OBJECT_PLACEHOLDER,
                    '\u{200b}',
                    '\u{200e}',
                    '\u{200f}',
                    '\u{2066}',
                    '\u{2067}',
                    '\u{2068}',
                    '\u{2069}'
                ]));
            }
        }
    }

    #[test]
    fn making_text_plain_takes_formatting_out_in_one_undoable_edit() {
        let text = "Hi Ana\nThe plan is ready";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        assert_eq!(
            document.make_plain(),
            None,
            "plain text has nothing to take out"
        );
        document.format("bold", text, 0, 2);
        document.format("color:#c0392b", text, 3, 6);
        let plan = text.find("plan").unwrap() as i32;
        document.set_link("https://example.org/plan", text, plan, plan + 4);
        document.update_selection(7, 7);
        document.insert_image(InlineImage::from_file_bytes(png(4, 4), "Chart").unwrap());
        document.insert_image(InlineImage::from_file_bytes(png(4, 4), "").unwrap());
        let caret = document.selection();
        let formatted_html = document.body_html();

        let selection = document.make_plain().unwrap();
        assert_eq!(
            document.text(),
            "Hi Ana\nChartThe plan <https://example.org/plan> is ready"
        );
        // The caret stays after the pictures' alt text.
        let placeholders = 2 * OBJECT_PLACEHOLDER.len_utf8() as i32;
        assert_eq!(
            selection.start,
            caret.start - placeholders + "Chart".len() as i32
        );
        assert!(
            document
                .style_runs()
                .iter()
                .all(|run| is_plain_style(&run.style, &document.base)),
            "{:?}",
            document.style_runs()
        );
        assert_eq!(document.make_plain(), None);
        // Undo brings the formatting and the pictures back.
        document.history("undo").unwrap();
        assert_eq!(document.body_html(), formatted_html);
    }

    #[test]
    fn plain_signatures_go_in_as_text() {
        use base64::Engine;
        let mut document = RichComposeDocument::default();
        document.load("Thanks", 6, 6);
        let logo = base64::engine::general_purpose::STANDARD.encode(png(4, 4));
        let html = format!(
            "<div><b>Zoë</b> · <a href=\"https://example.org\">Example</a><br>\
             <img src=\"data:image/png;base64,{logo}\" alt=\"Logo\"></div>"
        );
        let (_, block) = document.replace_signature(None, 6, Some(&html), true, true);
        let signature = "\n\n-- \nZoë · Example <https://example.org>\nLogo";
        assert_eq!(document.text(), format!("Thanks{signature}"));
        assert_eq!(block.as_deref(), Some(signature));
        assert!(
            document
                .style_runs()
                .iter()
                .all(|run| is_plain_style(&run.style, &document.base))
        );
    }

    #[test]
    fn images_can_go_out_with_other_files_at_the_same_size() {
        use base64::Engine;
        let mut document = RichComposeDocument::default();
        document.load("A\n\n", 1, 1);
        document.insert_image(InlineImage::from_file_bytes(png(40, 20), "Chart").unwrap());
        document.insert_image(InlineImage::from_file_bytes(png(30, 30), "").unwrap());
        let swapped = document.images().next().unwrap().id;
        let smaller: Arc<[u8]> = png(4, 2).into();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&smaller);
        let swap = |image: &InlineImage| (image.id == swapped).then(|| Arc::clone(&smaller));
        let html = document
            .body_html_with(HtmlPurpose::Editable, false, None, swap)
            .unwrap();
        // The other file, at the size the image shows, and the image left as it was.
        assert!(
            html.contains(&format!(
                "<img src=\"data:image/png;base64,{encoded}\" alt=\"Chart\" width=\"40\" \
                 height=\"20\""
            )),
            "{html}"
        );
        assert_eq!(html.matches("<img ").count(), 2);
        assert!(html.ends_with("<div><br></div><div><br></div>"), "{html}");
        let above = document
            .body_html_with(HtmlPurpose::Editable, true, None, swap)
            .unwrap();
        assert!(above.contains(&encoded) && !above.ends_with("<div><br></div>"));
        // The document keeps its own files.
        assert_eq!(
            document.images().next().unwrap().data.len(),
            png(40, 20).len()
        );
        assert_eq!(
            document.body_html_with(HtmlPurpose::Editable, false, None, |_| None),
            document.body_html()
        );
    }

    #[test]
    fn a_block_goes_in_between_lines_in_both_parts() {
        let text = "See the plan\n• Ship it\n\n-- \nAlex";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.set_link("https://example.org/plan", text, 8, 12);
        let at = text.find("\n\n-- ").unwrap();
        let block = "<div>Files</div>";
        // It goes in above the next line, after a list it ends, and at the end when no line
        // starts at its offset or after it.
        let html = document
            .body_html_with(HtmlPurpose::Editable, false, Some((at, block)), |_| None)
            .unwrap();
        assert_eq!(html.replacen(block, "", 1), document.body_html().unwrap());
        let (list, files, line) = (
            html.find("</ul>").unwrap(),
            html.find(block).unwrap(),
            html.find("<div>--&nbsp;</div>").unwrap(),
        );
        assert!(list < files && files < line, "{html}");
        let end = document
            .body_html_with(
                HtmlPurpose::Editable,
                true,
                Some((text.len(), block)),
                |_| None,
            )
            .unwrap();
        assert!(end.ends_with(block));
        // Or first, above a line that starts the text.
        let mut signed = RichComposeDocument::default();
        signed.load("-- \nAlex", 0, 0);
        let first = signed
            .body_html_with(HtmlPurpose::Editable, false, Some((0, block)), |_| None)
            .unwrap();
        assert_eq!(first, format!("{block}{}", signed.body_html().unwrap()));
        // In plain text, a link keeps its address with its text, above the split.
        assert_eq!(
            document.plain_text_around(at),
            (
                "See the plan <https://example.org/plan>\n• Ship it".to_owned(),
                "\n\n-- \nAlex".to_owned()
            )
        );
        let (above, below) = document.plain_text_around(at);
        assert_eq!(above + &below, document.plain_text());
    }

    #[test]
    fn images_show_at_a_chosen_size_and_carry_alt_text() {
        let mut document = RichComposeDocument::default();
        document.load("See ", 4, 4);
        document.insert_image(InlineImage::from_file_bytes(png(1200, 600), "").unwrap());
        document.insert_image(InlineImage::from_file_bytes(png(200, 100), "").unwrap());
        let text = document.text().to_owned();
        let first = 4..4 + OBJECT_PLACEHOLDER.len_utf8();
        let second = first.end..text.len();

        // Only a selection of one image has controls.
        document.update_selection(first.start as i32, first.end as i32);
        assert_eq!(
            document.selected_image().map(|image| image.width),
            Some(1200)
        );
        document.update_selection(0, text.len() as i32);
        assert!(document.selected_image().is_none());
        document.update_selection(4, 4);
        assert!(document.selected_image().is_none());

        let selected = |document: &RichComposeDocument, range: &std::ops::Range<usize>| {
            document
                .style_at(range.start)
                .unwrap()
                .image()
                .cloned()
                .unwrap()
        };
        document.format(
            "image-size:medium",
            &text,
            first.start as i32,
            first.end as i32,
        );
        let image = selected(&document, &first);
        assert_eq!(image.shown_width, Some(320));
        assert_eq!(ImageSize::of(&image), Some(ImageSize::Medium));
        let html = document.body_html().unwrap();
        assert!(
            html.contains("width=\"320\" height=\"160\" style=\"width:320px;"),
            "{html}"
        );

        // A size wider than the image leaves it as it is.
        document.format(
            "image-size:large",
            &text,
            second.start as i32,
            second.end as i32,
        );
        assert_eq!(selected(&document, &second).shown_width, None);
        assert!(!ImageSize::Large.fits(200) && ImageSize::Small.fits(200));

        document.format(
            "image-alt:  Sales   by month ",
            &text,
            first.start as i32,
            first.end as i32,
        );
        assert_eq!(&*selected(&document, &first).alt, "Sales by month");
        assert_eq!(
            document.text_with_image_descriptions(),
            "See [image: Sales by month][image]"
        );
        // Both reopen as they were.
        let reopened = reopened(&document);
        let image = reopened.images().next().unwrap();
        assert_eq!(
            (image.shown_width, &*image.alt),
            (Some(320), "Sales by month")
        );

        // Each change undoes on its own, and back to its own size.
        document.history("undo");
        assert_eq!(&*selected(&document, &first).alt, "");
        document.history("undo");
        assert_eq!(selected(&document, &first).shown_width, None);
        document.history("redo");
        assert_eq!(selected(&document, &first).shown_width, Some(320));
        document.format(
            "image-size:original",
            &text,
            first.start as i32,
            first.end as i32,
        );
        assert_eq!(selected(&document, &first).shown_width, None);
    }

    #[test]
    fn dragging_an_image_corner_gives_it_a_width_of_its_own() {
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document.insert_image(InlineImage::from_file_bytes(png(1000, 500), "").unwrap());
        let text = document.text().to_owned();
        let end = text.len() as i32;
        let shown = |document: &RichComposeDocument| document.images().next().unwrap().shown_width;
        document.format("image-width:437", &text, 0, end);
        assert_eq!(shown(&document), Some(437));
        assert_eq!(ImageSize::of(document.images().next().unwrap()), None);
        // Never past its own width, and never too small to find again.
        document.format("image-width:1400", &text, 0, end);
        assert_eq!(shown(&document), None);
        document.format("image-width:3", &text, 0, end);
        assert_eq!(shown(&document), Some(MIN_IMAGE_WIDTH));
        document.format("image-width:wide", &text, 0, end);
        assert_eq!(shown(&document), Some(MIN_IMAGE_WIDTH));
        document.history("undo");
        assert_eq!(shown(&document), None);
    }

    #[test]
    fn reopened_messages_keep_the_default_text_style() {
        let mut document = RichComposeDocument::default();
        document.set_base_style(FontFamily::Serif, TextSize::Large);
        document.load("Hello", 5, 5);
        document.format("bold", "Hello", 0, 5);
        let html = document.body_html().unwrap();

        let mut reopened = RichComposeDocument::default();
        reopened.set_base_style(FontFamily::Serif, TextSize::Large);
        reopened.load_html(&html, "Hello").unwrap();
        // Remove formatting goes back to it.
        reopened.format("clear", "Hello", 0, 5);
        let style = reopened.style_at(0).unwrap();
        assert_eq!(
            (style.family.clone(), style.size, style.marks),
            (FontFamily::Serif, TextSize::Large, 0)
        );
    }

    #[test]
    fn messages_from_other_apps_reopen_with_their_formatting_and_images() {
        use base64::Engine;
        let png = base64::engine::general_purpose::STANDARD.encode(png(40, 20));
        let html = format!(
            "<div dir=\"ltr\"><div>Hi <b>Jamie</b>,</div><div><br></div>\
             <div><img src=\"data:image/png;base64,{png}\" alt=\"Chart\" width=\"30\"><br></div>\
             <ul><li>First</li><li>Second</li></ul></div>"
        );
        let mut document = RichComposeDocument::default();
        document.set_base_style(FontFamily::Serif, TextSize::Normal);
        // What the composer itself didn't write doesn't reopen as its own.
        assert!(document.load_html(&html, "Hi Jamie,").is_none());
        document.load_foreign_html(&html).unwrap();
        assert_eq!(document.text(), "Hi Jamie,\n\n\u{fffc}\n• First\n• Second");
        let jamie = document.text().find("Jamie").unwrap();
        assert_eq!(document.style_at(jamie).unwrap().marks, BOLD);
        let image = document.images().next().unwrap();
        assert_eq!(
            (image.width, image.shown_width, &*image.alt),
            (40, Some(30), "Chart")
        );
        // Its usual font becomes the message's, and nothing is left to undo.
        assert_eq!(document.style_at(0).unwrap().family, FontFamily::Serif);
        assert!(document.history("undo").is_none());

        let mut untouched = RichComposeDocument::default();
        untouched.load("Kept", 4, 4);
        assert!(untouched.load_foreign_html("<div><br></div>").is_none());
        assert_eq!(untouched.text(), "Kept");
    }

    /// A few photos are over what a paste may take, and text of that size still is (#1788).
    #[test]
    fn a_message_edited_as_new_keeps_photos_larger_than_a_paste() {
        use base64::Engine;
        let mut photo = png(40, 20);
        photo.resize(crate::compose_paste::MAX_HTML_BYTES / 2, 0);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&photo);
        let photo_html = format!("<div><img src=\"data:image/png;base64,{encoded}\"></div>");
        let html = format!("<p>Hi <b>Jamie</b></p>{photo_html}{photo_html}<p>Bye</p>");
        assert!(html.len() > crate::compose_paste::MAX_HTML_BYTES);

        let mut document = RichComposeDocument::default();
        document.load_foreign_html(&html).unwrap();
        assert_eq!(document.images().count(), 2);
        assert!(document.images().all(|image| *image.data == *photo));
        let jamie = document.text().find("Jamie").unwrap();
        assert_eq!(document.style_at(jamie).unwrap().marks, BOLD);
        assert!(crate::compose_paste::styled_text(&html, &document.base).is_none());

        // However its address is written.
        let mut lines = encoded.clone();
        lines.insert_str(encoded.len() / 2, "\r\n ");
        let html = html
            .replace("data:image/png", "Data:IMAGE/PNG")
            .replace(&encoded, &lines);
        document.load_foreign_html(&html).unwrap();
        assert_eq!(document.images().count(), 2);
        assert!(document.images().all(|image| *image.data == *photo));

        let long = "<b>Long</b> ".repeat(crate::compose_paste::MAX_HTML_BYTES / 12 + 1);
        assert!(document.load_foreign_html(&long).is_none());
    }

    #[test]
    fn a_message_edited_as_new_gains_no_lines_each_time_it_is_saved() {
        use base64::Engine;
        let photo = base64::engine::general_purpose::STANDARD.encode(png(40, 20));
        let mut document = RichComposeDocument::default();
        document
            .load_foreign_html(&format!(
                "<p>Hi</p><p><img src=\"data:image/png;base64,{photo}\"></p><p>Bye</p>"
            ))
            .unwrap();
        let text = document.text().to_owned();
        assert_eq!(text, "Hi\n\n\u{fffc}\n\nBye");
        for _ in 0..3 {
            let html = document.body_html().unwrap();
            document = RichComposeDocument::default();
            document.load_html(&html, &text).unwrap();
            assert_eq!(document.text(), text);
            // Its lines come back from its HTML alone too.
            document.load_foreign_html(&html).unwrap();
            assert_eq!(document.text(), text);
        }
    }

    #[test]
    fn signatures_go_in_with_their_formatting_and_swap_in_place() {
        use base64::Engine;
        let logo = base64::engine::general_purpose::STANDARD.encode(png(60, 20));
        // One the composer wrote, with a picture, and an older plain one.
        let mut source = RichComposeDocument::default();
        source.load("Zoë Ortiz\nEngineer\n", 0, 0);
        source.format("bold", "Zoë Ortiz\nEngineer\n", 0, "Zoë Ortiz".len() as i32);
        let end = source.text().len() as i32;
        source.update_selection(end, end);
        source.insert_image(InlineImage::from_file_bytes(png(60, 20), "Logo").unwrap());
        let rich = source.body_html().unwrap();
        assert!(rich.contains(&logo[..20]));
        let plain = "<div>Pat Lee<br>Support</div>";

        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        let (selection, block) = document.replace_signature(None, 0, Some(&rich), false, true);
        let block = block.unwrap();
        assert_eq!(block, "\n\n-- \nZoë Ortiz\nEngineer\n\u{fffc}");
        assert_eq!(document.text(), block);
        // The caret stays above it, where the message is written.
        assert_eq!((selection.start, selection.end), (0, 0));
        let name = document.text().find("Zoë").unwrap();
        assert_eq!(document.style_at(name).unwrap().marks, BOLD);
        assert_eq!(&*document.images().next().unwrap().alt, "Logo");
        assert_eq!(document.style_at(0).unwrap().marks, 0);

        // Writing goes on above it, and another signature takes its place.
        let written = format!("Hello{}", document.text());
        document.synchronize(&written, 5, 5);
        let (selection, swapped) =
            document.replace_signature(Some(&block), 0, Some(plain), false, true);
        let swapped = swapped.unwrap();
        assert_eq!(document.text(), "Hello\n\n-- \nPat Lee\nSupport");
        assert_eq!(swapped, "\n\n-- \nPat Lee\nSupport");
        assert_eq!((selection.start, selection.end), (5, 5));
        assert!(document.images().next().is_none());

        // One undo brings the first back, and no signature takes it out.
        document.history("undo");
        assert_eq!(document.text(), format!("Hello{block}"));
        document.history("redo");
        let (_, none) = document.replace_signature(Some(&swapped), 0, None, false, true);
        assert_eq!((document.text(), none), ("Hello", None));
        // Nothing to swap is no edit.
        let (_, none) = document.replace_signature(None, 5, Some("<div> </div>"), false, true);
        assert_eq!((document.text(), none), ("Hello", None));
        document.history("undo");
        assert_eq!(document.text(), format!("Hello{swapped}"));
    }

    #[test]
    fn a_signature_can_go_in_without_the_separator_line() {
        let plain = "<div>Pat Lee<br>Support</div>";
        let mut document = RichComposeDocument::default();
        document.load("Hello", 5, 5);
        let (_, block) = document.replace_signature(None, 5, Some(plain), false, false);
        let block = block.unwrap();
        assert_eq!(block, "\n\nPat Lee\nSupport");
        assert_eq!(document.text(), "Hello\n\nPat Lee\nSupport");
        // A block from an account with the line swaps for one without, and back.
        let (_, with_line) = document.replace_signature(Some(&block), 5, Some(plain), false, true);
        assert_eq!(document.text(), "Hello\n\n-- \nPat Lee\nSupport");
        let (_, without) =
            document.replace_signature(with_line.as_deref(), 5, Some(plain), false, false);
        assert_eq!(
            (document.text(), without.as_deref()),
            ("Hello\n\nPat Lee\nSupport", Some(block.as_str()))
        );
    }

    #[test]
    fn a_signature_with_a_separator_line_of_its_own_gets_no_second_one() {
        for (html, plain) in [
            ("<div>-- <br>Pat Lee</div>", false),
            ("<div>-- <br>Pat Lee</div>", true),
            ("<div>Best,<br>--<br>Pat Lee</div>", false),
        ] {
            let mut document = RichComposeDocument::default();
            document.load("Hello", 5, 5);
            let (_, block) = document.replace_signature(None, 5, Some(html), plain, true);
            let block = block.unwrap();
            assert!(!block.starts_with(SIGNATURE_SEPARATOR), "{block:?}");
            assert_eq!(block.matches("--").count(), 1, "{block:?}");
        }
        // Dashes inside a line aren't one.
        let mut document = RichComposeDocument::default();
        document.load("Hello", 5, 5);
        let (_, block) =
            document.replace_signature(None, 5, Some("<div>Pat -- Lee</div>"), false, true);
        assert_eq!(block.as_deref(), Some("\n\n-- \nPat -- Lee"));
    }

    #[test]
    fn signatures_open_to_write_and_preview_with_their_pictures() {
        // Written in the composer, plain unless formatted.
        let mut written = RichComposeDocument::default();
        written.load("Zoë Ortiz\n", 0, 0);
        written.format("color:#0b5394", "Zoë Ortiz\n", 0, "Zoë Ortiz".len() as i32);
        let end = written.text().len() as i32;
        written.update_selection(end, end);
        written.insert_image(InlineImage::from_file_bytes(png(60, 20), "Logo").unwrap());
        let html = written.body_html().unwrap();

        let mut editor = RichComposeDocument::default();
        editor.load_signature_html(&html);
        assert_eq!(editor.text(), "Zoë Ortiz\n\u{fffc}");
        assert!(!editor.changed_since_saved());
        assert!(editor.history("undo").is_none());
        editor.format("bold", "Zoë Ortiz\n\u{fffc}", 0, 3);
        assert!(editor.changed_since_saved());
        editor.mark_saved();
        assert!(!editor.changed_since_saved());

        assert_eq!(signature_preview(&html), "Zoë Ortiz\n[image: Logo]");
        assert_eq!(
            signature_preview("<div>Pat Lee<br>Support</div>"),
            "Pat Lee\nSupport"
        );
        assert_eq!(signature_preview("<div> </div>"), "");

        // In a message, plain text takes the message's font and size, and set ones stay.
        let mut message = RichComposeDocument::default();
        message.set_base_style(FontFamily::Serif, TextSize::Large);
        message.load("", 0, 0);
        let (_, block) = message.replace_signature(None, 0, Some(&html), false, true);
        assert!(block.is_some());
        let name = message.text().find("Zoë").unwrap();
        let style = message.style_at(name).unwrap();
        assert_eq!(
            (style.family.clone(), style.size, style.color),
            (FontFamily::Serif, TextSize::Large, Some(0x0b5394))
        );
    }

    #[test]
    fn text_next_to_an_image_is_text() {
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document.insert_image(InlineImage::from_file_bytes(png(4, 4), "").unwrap());
        let text = format!("{}x", document.text());
        let end = text.len() as i32;
        document.synchronize_key_edit(&text, end, end, "x");
        assert_eq!(document.style_at(text.len() - 1).unwrap().embed, None);
        assert_eq!(document.images().count(), 1);

        // Removing formatting leaves the image.
        document.format("bold", &text, 0, end);
        document.format("clear", &text, 0, end);
        assert_eq!(document.images().count(), 1);

        // Typing over it takes it out, and undo puts it back.
        document.update_selection(0, 3);
        let typed = "yx";
        document.synchronize_key_edit(typed, 1, 1, "y");
        assert_eq!(document.images().count(), 0);
        document.history("undo").unwrap();
        assert_eq!(document.images().count(), 1);
    }

    #[test]
    fn only_the_styles_the_composer_writes_reopen() {
        for (html, text) in [
            ("<div><span style=\"color:red\">red</span></div>", "red"),
            (
                "<div><span style=\"color:rgb(1, 2, 3)\">rgb</span></div>",
                "rgb",
            ),
            ("<div><span style=\"font-size:13px\">px</span></div>", "px"),
            (
                "<div><span style=\"font-family:Comic Sans MS\">comic</span></div>",
                "comic",
            ),
            (
                "<div style=\"text-align:justify\">justified</div>",
                "justified",
            ),
            (
                "<div align=\"center\" style=\"text-align:right\">mixed</div>",
                "mixed",
            ),
            (
                "<div><strong style=\"color:#d93025\">red</strong></div>",
                "red",
            ),
        ] {
            let mut document = RichComposeDocument::default();
            document.load("unchanged", 0, 0);
            assert_eq!(document.load_html(html, text), None, "{html}");
            assert_eq!(document.text(), "unchanged");
        }
    }

    /// A signature as a browser copies it from a signature generator: the logo in a cell on the
    /// left, the details beside it with rules between them (#549).
    fn layout_signature() -> String {
        use base64::Engine;
        let logo = base64::engine::general_purpose::STANDARD.encode(png(48, 48));
        format!(
            "<html><body><!--StartFragment--><table role=\"presentation\" cellpadding=\"0\" \
             cellspacing=\"0\" border=\"0\"><tr><td valign=\"top\" style=\"padding-right:12px\">\
             <img src=\"data:image/png;base64,{logo}\" width=\"48\" height=\"48\" alt=\"Logo\">\
             </td><td valign=\"top\"><b>Zoë Ortiz</b><br>Head of design<hr \
             style=\"border:0;border-top:1px solid #d0d7de\"><a href=\"https://example.org\">\
             example.org</a><script>alert(1)</script></td></tr></table><!--EndFragment-->\
             </body></html>"
        )
    }

    #[test]
    fn a_signature_keeps_a_pasted_layout_that_a_message_takes_as_text() {
        let pasted = layout_signature();
        let mut signature = RichComposeDocument::default();
        signature.load("", 0, 0);
        let selection = signature.paste_html(&pasted, PastedLayout::Keep).unwrap();
        assert_eq!(signature.text(), "\u{fffc}");
        assert_eq!(selection, ComposeSelection { start: 3, end: 3 });
        let block = Arc::clone(signature.layouts().next().unwrap());
        for kept in [
            "<table role=\"presentation\" cellpadding=\"0\"",
            "valign=\"top\"",
            "style=\"padding-right:12px\"",
            "src=\"data:image/png;base64,",
            "<hr style=\"border:0;border-top:1px solid #d0d7de\">",
            "href=\"https://example.org\"",
        ] {
            assert!(block.html.contains(kept), "{kept} in {}", block.html);
        }
        assert!(!block.html.contains("script"), "{}", block.html);
        // It goes out as it is, and opens to write again as the same block.
        let html = signature.body_html().unwrap();
        assert!(
            html.starts_with("<div><div class=\"flectar-layout\"><table"),
            "{html}"
        );
        let mut reopened = RichComposeDocument::default();
        reopened.load_signature_html(&html);
        assert_eq!(reopened.text(), "\u{fffc}");
        assert_eq!(reopened.layouts().next().unwrap().html, block.html);
        // Saving it cleans it the same way again.
        let saved = flectar_mail_core::signatures::sanitize_html(&html);
        assert_eq!(saved, html);

        // A message takes the same copy as text in its own formatting.
        let mut message = RichComposeDocument::default();
        message.load("", 0, 0);
        message.paste_html(&pasted, PastedLayout::Merge).unwrap();
        assert!(message.layouts().next().is_none());
        assert!(
            message.text().contains("Zoë Ortiz\nHead of design"),
            "{:?}",
            message.text()
        );
        // A copy with nothing laid out goes in as text in a signature too.
        signature
            .paste_html("<b>Pat</b> Lee", PastedLayout::Keep)
            .unwrap();
        assert_eq!(signature.text(), "\u{fffc}Pat Lee");
    }

    #[test]
    fn a_layout_block_reads_as_its_text_in_plain_text() {
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document
            .paste_html(&layout_signature(), PastedLayout::Keep)
            .unwrap();
        // Its cells sit side by side, a tab apart, as browsers write a table's text.
        let plain = document.plain_text();
        assert!(
            plain.starts_with("[image: Logo]\tZoë Ortiz\nHead of design"),
            "{plain:?}"
        );
        assert!(plain.ends_with("example.org"), "{plain:?}");
        assert_eq!(document.text_with_image_descriptions(), plain);
        assert_eq!(
            signature_preview(&document.body_html().unwrap()),
            plain,
            "Settings previews it as its text"
        );
        // Taking the formatting out leaves its text.
        let end = document.text().len() as i32;
        document.format("clear", document.text().to_owned().as_str(), 0, end);
        assert!(
            document.layouts().next().is_some(),
            "clearing styles keeps it"
        );
        assert!(document.make_plain().is_some());
        assert!(document.layouts().next().is_none());
        assert!(document.text().contains("Head of design"));
    }

    #[test]
    fn signatures_from_elsewhere_keep_their_tables_as_a_block() {
        // As another mail app wrote it, outside the composer.
        let thunderbird = "<div>Best,</div><table cellpadding=\"4\"><tr><td><b>Ana</b></td>\
                           <td>List moderator</td></tr></table>";
        let mut editor = RichComposeDocument::default();
        editor.load_signature_html(thunderbird);
        assert_eq!(editor.text(), "\u{fffc}");
        let block = editor.layouts().next().unwrap();
        // Marked for screen readers as a table that only lays it out.
        assert!(
            block
                .html
                .contains("<div>Best,</div><table cellpadding=\"4\" role=\"presentation\">")
        );
        // In a message, it goes in under the separator as a block, and as text in plain text.
        let mut message = RichComposeDocument::default();
        message.load("", 0, 0);
        let (_, inserted) = message.replace_signature(None, 0, Some(thunderbird), false, true);
        assert_eq!(inserted.as_deref(), Some("\n\n-- \n\u{fffc}"));
        let mut plain = RichComposeDocument::default();
        plain.load("", 0, 0);
        let (_, inserted) = plain.replace_signature(None, 0, Some(thunderbird), true, true);
        assert_eq!(
            inserted.as_deref(),
            Some("\n\n-- \nBest,\nAna\tList moderator")
        );
        // One with nothing laid out opens as text to edit, as before.
        editor.load_signature_html("<div>Pat Lee<br><i>Support</i></div>");
        assert_eq!(editor.text(), "Pat Lee\nSupport");
        assert!(editor.layouts().next().is_none());
    }

    #[test]
    fn a_message_kept_as_it_was_sent_reopens_with_its_formatting() {
        // A message taken back with Undo, or one that couldn't be sent, stays in Drafts as it
        // was sent: its plain-text part writes out each link's address, names each picture,
        // reads its signature's layout as text and turns its quote blocks into plain-text
        // quotes, while its HTML holds what was written.
        let text = "Hi team,\nThe plan is ready.\n│ Can we ship Friday?\nThanks";
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        let team = text.find("team").unwrap() as i32;
        document.format("bold", text, team, team + 4);
        let plan = text.find("plan").unwrap() as i32;
        document.set_link("https://example.org/plan", text, plan, plan + 4);
        let ready = text.find("ready").unwrap() as i32;
        document.update_selection(ready, ready);
        document.insert_image(InlineImage::from_file_bytes(png(40, 20), "Q3 chart").unwrap());
        let mut signature = RichComposeDocument::default();
        signature.load("", 0, 0);
        signature
            .paste_html(&layout_signature(), PastedLayout::Keep)
            .unwrap();
        let end = document.text().len();
        document.replace_signature(
            None,
            end,
            Some(&signature.body_html().unwrap()),
            false,
            true,
        );

        let html = document.body_html().unwrap();
        let sent = with_plain_text_quotes(&document.plain_text());
        for written_out in [
            "plan <https://example.org/plan>",
            "[image: Q3 chart]ready",
            "\n> Can we ship Friday?\n",
            "\n-- \n[image: Logo]\tZoë Ortiz\nHead of design",
        ] {
            assert!(sent.contains(written_out), "{written_out:?} in {sent:?}");
        }
        let mut reopened = RichComposeDocument::default();
        let caret = reopened
            .load_html(&html, &sent)
            .expect("the message as it was sent");
        assert_eq!(reopened.text(), document.text());
        assert_eq!(reopened.body_html(), document.body_html());
        let end = reopened.text().len() as i32;
        assert_eq!(caret, ComposeSelection { start: end, end });
        assert_eq!(reopened.history("undo"), None);

        // A server's copy comes back as format=flowed, without the spaces that end its lines,
        // the signature separator's included.
        let flowed = sent.replace(" \n", "\n");
        assert_ne!(flowed, sent);
        let mut reopened = RichComposeDocument::default();
        assert!(reopened.load_html(&html, &flowed).is_some());
        assert_eq!(reopened.text(), document.text());

        // A plain-text part that says something else still opens as that text.
        let changed = sent.replace("Thanks", "Cheers");
        assert!(
            RichComposeDocument::default()
                .load_html(&html, &changed)
                .is_none()
        );
    }

    #[test]
    fn a_draft_reopens_where_another_version_read_its_layout_block_otherwise() {
        for (signature, read) in [
            (
                "<table><tr><td><b>Ana</b></td><td><p>List</p><p>moderator</p></td></tr></table>",
                "Ana\n\nList\n\nmoderator",
            ),
            (
                "<table><tr><td>Logo</td><td><div>Ada</div><div>Sales</div></td></tr></table>",
                "Logo\nAda\nSales",
            ),
            (
                "<table><tr><td>Ada</td><td><blockquote>one<br><br>two</blockquote></td></tr></table>",
                "Ada\n> one\n\n> two",
            ),
        ] {
            let mut message = RichComposeDocument::default();
            message.load("Thanks", 6, 6);
            message.replace_signature(None, 6, Some(signature), false, true);
            assert!(message.layouts().next().is_some());
            let html = message.body_html().unwrap();
            let saved = format!("Thanks\n\n-- \n{read}");
            assert_ne!(message.plain_text(), saved);
            let reopen = |text: &str| RichComposeDocument::default().load_html(&html, text);
            assert!(reopen(&saved).is_some(), "{signature}");
            assert!(reopen(&saved.replace("Thanks", "Cheers")).is_none());
            assert!(reopen(&saved.replace(char::is_whitespace, "")).is_none());

            let reply = format!("{saved}\n\nBob wrote:\n> Hi");
            assert!(reopen(&reply).is_none());
            let mut start = RichComposeDocument::default();
            assert_eq!(start.load_html_start(&html, &reply), Some(saved.len()));
        }
    }

    #[test]
    fn a_plain_draft_holds_the_signature_that_another_version_read_otherwise() {
        let signature =
            "<table><tr><td>Logo</td><td><div>Ada</div><div>Sales</div></td></tr></table>";
        let mut draft = RichComposeDocument::default();
        // Its first cell can be empty, as without a logo from the web.
        let corner =
            "<table><tr><td></td><td>Ada</td></tr><tr><td>Tel</td><td>123</td></tr></table>";
        for (read, signature) in [
            ("Logo\tAda\nSales", signature),
            ("Logo\nAda\nSales", signature),
            ("Logo\n\nAda\n\nSales", signature),
            ("\tAda\nTel\t123", corner),
            ("Ada\nTel\t123", corner),
            // So can its first row, and either held a space.
            (" \tAda\nTel\t123", corner),
            ("\nAda\nTel\t123", corner),
            (" \t \n\n \tAda\nTel\t123", corner),
        ] {
            let saved = format!("Thanks\n\n-- \n{read}");
            draft.load(&saved, 0, 0);
            let found = draft.signature_before(saved.len(), signature);
            assert_eq!(found, Some("Thanks".len()..saved.len()), "{read:?}");
        }
        for other in ["Logo\nEve\nSales", "LogoAda\nSales", "Ada\nSales"] {
            let saved = format!("Thanks\n\n-- \n{other}");
            draft.load(&saved, 0, 0);
            assert_eq!(draft.signature_before(saved.len(), signature), None);
        }
    }

    #[test]
    fn drafts_reopen_with_their_layout_blocks() {
        let mut signature = RichComposeDocument::default();
        signature.load("", 0, 0);
        signature
            .paste_html(&layout_signature(), PastedLayout::Keep)
            .unwrap();
        let html = signature.body_html().unwrap();
        let mut message = RichComposeDocument::default();
        message.load("Thanks", 6, 6);
        message.replace_signature(None, 6, Some(&html), false, true);
        let draft_html = message
            .body_html_with(HtmlPurpose::Editable, false, None, |_| None)
            .unwrap();
        let draft_text = message.text().to_owned();
        assert_eq!(draft_text, "Thanks\n\n-- \n\u{fffc}");

        let mut reopened = RichComposeDocument::default();
        assert!(reopened.load_html(&draft_html, &draft_text).is_some());
        assert_eq!(reopened.text(), draft_text);
        assert_eq!(
            reopened.layouts().next().unwrap().html,
            signature.layouts().next().unwrap().html
        );
        // A server's sanitized copy keeps the class among other attributes.
        let served = draft_html.replace(
            "<div class=\"flectar-layout\">",
            "<div data-x=\"1\" class=\"flectar-layout x\">",
        );
        let mut reopened = RichComposeDocument::default();
        assert!(reopened.load_html(&served, &draft_text).is_some());
        assert!(reopened.layouts().next().is_some());
        // What a block holds is cleaned again, whoever wrote it.
        let tampered = draft_html.replace(
            "<table",
            "<img src=\"https://tracker.example/p.gif\"><table onclick=\"x()\"",
        );
        let mut reopened = RichComposeDocument::default();
        assert!(reopened.load_html(&tampered, &draft_text).is_some());
        let block = reopened.layouts().next().unwrap();
        assert!(!block.html.contains("tracker.example"), "{}", block.html);
        assert!(!block.html.contains("onclick"), "{}", block.html);
    }

    #[test]
    fn a_layout_block_edits_as_text_and_takes_no_link() {
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document
            .paste_html(&layout_signature(), PastedLayout::Keep)
            .unwrap();
        let text = document.text().to_owned();
        let end = text.len() as i32;
        document.set_link("https://example.com", &text, 0, end);
        assert_eq!(document.style_at(0).unwrap().link, None);
        assert!(!document.body_html().unwrap().contains("example.com"));

        // Selected, it's taken apart into lines, which undo puts back together.
        document.update_selection(0, end);
        assert!(document.selected_layout().is_some());
        assert!(document.selected_image().is_none());
        document.format("layout-text", &text, 0, end);
        assert!(document.layouts().next().is_none());
        assert_eq!(document.images().count(), 1);
        assert!(
            document
                .text()
                .starts_with("\u{fffc}\tZoë Ortiz\nHead of design\nexample.org"),
            "{:?}",
            document.text()
        );
        document.history("undo");
        assert_eq!(document.text(), text);
        assert!(document.layouts().next().is_some());
    }

    #[test]
    fn a_copied_layout_block_pastes_back_as_a_block() {
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document
            .paste_html(&layout_signature(), PastedLayout::Keep)
            .unwrap();
        let end = document.text().len() as i32;
        document.update_selection(0, end);
        let (html, plain) = document.selection_html().unwrap();
        // Other apps get its text, the logo as its alt text.
        assert_eq!(plain, "Logo\tZoë Ortiz\nHead of design\nexample.org");
        let mut message = RichComposeDocument::default();
        message.load("", 0, 0);
        message.paste_html(&html, PastedLayout::Merge).unwrap();
        assert_eq!(message.text(), "\u{fffc}");
        assert!(message.layouts().next().is_some());
    }

    #[test]
    fn a_layout_block_is_edited_by_hand_with_its_pictures_referred_to() {
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document
            .paste_html(&layout_signature(), PastedLayout::Keep)
            .unwrap();
        let before = Arc::clone(document.layouts().next().unwrap());
        let end = document.text().len() as i32;
        document.update_selection(0, end);
        // Its picture is referred to rather than written out.
        let (html, pictures) = document.selected_layout().unwrap().html_to_edit();
        assert_eq!(pictures.len(), 1);
        assert!(pictures[0].starts_with("data:image/png;base64,"));
        assert!(html.contains("src=\"cid:picture1\""), "{html}");
        assert!(!html.contains("data:"), "{html}");

        let edited = html.replace("Head of design", "Head of product");
        let restored = with_pictures_restored(&edited, &pictures);
        let selection = document.replace_selected_layout(&restored).unwrap();
        assert_eq!(selection, ComposeSelection { start: 0, end: 3 });
        let after = Arc::clone(document.layouts().next().unwrap());
        assert!(after.html.contains("Head of product"), "{}", after.html);
        assert!(after.html.contains(&pictures[0]), "its picture is back");
        // One undo puts the block back as it was.
        document.history("undo");
        assert_eq!(document.layouts().next().unwrap().html, before.html);

        // HTML with nothing to show changes nothing, and a reference to no picture goes.
        document.update_selection(0, end);
        assert_eq!(document.replace_selected_layout("<div> </div>"), None);
        assert_eq!(document.layouts().next().unwrap().html, before.html);
        let unknown =
            with_pictures_restored("<p>Pat<img src=\"cid:picture9\" alt=\"x\"></p>", &pictures);
        document.replace_selected_layout(&unknown).unwrap();
        assert_eq!(&*document.layouts().next().unwrap().html, "<p>Pat</p>");
        // Only a selected layout block is replaced.
        document.load("Text", 0, 4);
        assert_eq!(document.replace_selected_layout(&restored), None);
    }

    #[test]
    fn signatures_keep_their_formatting_through_their_cleaner() {
        // The cleaner writes font lists with spaces around their commas.
        let mut written = RichComposeDocument::default();
        written.load("Zoë Ortiz\n", 0, 0);
        written.format("family:serif", "Zoë Ortiz\n", 0, "Zoë Ortiz".len() as i32);
        let saved = flectar_mail_core::signatures::sanitize_html(&written.body_html().unwrap());
        assert!(saved.contains("Times New Roman , Times , serif"), "{saved}");
        assert!(import_body_html(&saved).is_some(), "{saved}");
        let mut reopened = RichComposeDocument::default();
        reopened.load_signature_html(&saved);
        assert_eq!(reopened.style_at(0).unwrap().family, FontFamily::Serif);

        // So does an installed font, by name.
        written.format(
            "family:Comic Sans MS",
            "Zoë Ortiz\n",
            0,
            "Zoë Ortiz".len() as i32,
        );
        let saved = flectar_mail_core::signatures::sanitize_html(&written.body_html().unwrap());
        assert!(import_body_html(&saved).is_some(), "{saved}");
        reopened.load_signature_html(&saved);
        assert_eq!(
            reopened.style_at(0).unwrap().family,
            FontFamily::Named("Comic Sans MS".into())
        );
    }

    fn indented(text: &str, at: usize, kind: &str) -> RichComposeDocument {
        let mut document = RichComposeDocument::default();
        document.load(text, 0, 0);
        document.format(kind, text, at as i32, at as i32);
        assert_style_coverage(&document);
        document
    }

    #[test]
    fn indent_nests_an_item_in_the_list_above_and_renumbers() {
        let text = "1. a\n2. b\n3. c";
        let mut document = indented(text, 7, "indent");
        assert_eq!(document.text(), "1. a\n\t1. b\n2. c");
        assert_eq!(document.selection().start, 8);
        assert_eq!(
            document.body_html().as_deref(),
            Some("<ol><li>a<ol><li>b</li></ol></li><li>c</li></ol>")
        );
        let current = document.text().to_owned();
        document.format("outdent", &current, 8, 8);
        assert_eq!(document.text(), text);
        document.history("undo").unwrap();
        assert_eq!(document.text(), "1. a\n\t1. b\n2. c");
        assert_style_coverage(&document);
    }

    #[test]
    fn indent_moves_every_selected_line_and_stops_at_the_edge() {
        let mut document = RichComposeDocument::default();
        document.load("one\ntwo\nthree", 0, 0);
        document.format("indent", "one\ntwo\nthree", 0, 7);
        assert_eq!(document.text(), "\tone\n\ttwo\nthree");
        assert_eq!(document.selection(), ComposeSelection { start: 0, end: 9 });
        let text = document.text().to_owned();
        document.format("outdent", &text, 0, 9);
        document.format("outdent", "one\ntwo\nthree", 0, 7);
        assert_eq!(document.text(), "one\ntwo\nthree");
        assert_style_coverage(&document);
    }

    #[test]
    fn an_indent_reopens_from_css_a_server_wrote_its_own_way() {
        for css in [
            "text-align:center;margin-left:40px",
            "text-align: center; margin-left: 40px;",
            " text-align : center ; margin-left : 40px ; ",
        ] {
            let mut document = RichComposeDocument::default();
            let html = format!("<div align=\"center\" style=\"{css}\">Note</div>");
            assert!(document.load_html(&html, "\tNote").is_some(), "{css}");
            assert_eq!(document.text(), "\tNote");
            assert_eq!(document.active_marks().align, Alignment::Center);
        }
        for css in [
            "margin-left:41px",
            "margin-left:-40px",
            "margin-left:40px 0",
        ] {
            let html = format!("<div style=\"{css}\">Note</div>");
            let mut document = RichComposeDocument::default();
            assert!(document.load_html(&html, "\tNote").is_none(), "{css}");
        }
    }

    #[test]
    fn nested_lists_and_indented_paragraphs_go_out_and_reopen() {
        for text in [
            "• a\n\t• b\n\t\t1. c\n\t\t2. d\n• e",
            "1. a\n\t• b\n2. c",
            "\tIndented\nPlain\n\t\tFurther",
            "\t\t• deep\n• top",
            "│ quoted\n\t│ further",
        ] {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            let html = document.body_html().unwrap();
            let mut reopened = RichComposeDocument::default();
            assert!(reopened.load_html(&html, text).is_some(), "{html}");
            assert_eq!(reopened.text(), text, "{html}");
        }
        assert_eq!(
            html_for("\tIndented\nPlain"),
            "<div style=\"margin-left:40px\">Indented</div><div>Plain</div>"
        );
        assert_eq!(
            html_for("\t\t• deep"),
            "<ul><li style=\"list-style-type:none\"><ul><li style=\"list-style-type:none\"><ul><li>deep</li></ul></li></ul></li></ul>"
        );
        assert_eq!(
            html_for("• a\n\t1. b\n\t2. c\n• d"),
            "<ul><li>a<ol><li>b</li><li>c</li></ol></li><li>d</li></ul>"
        );
    }

    #[test]
    fn enter_keeps_the_indent_and_leaves_a_nested_list_a_step_at_a_time() {
        let mut document = RichComposeDocument::default();
        document.synchronize("1. a\n\t1. b", 10, 10);
        document.synchronize_key_edit("1. a\n\t1. b\n", 11, 11, "\n");
        assert_eq!(document.text(), "1. a\n\t1. b\n\t2. ");
        let text = format!("{}\n", document.text());
        let at = text.len() as i32;
        let selection = document.synchronize_key_edit(&text, at, at, "\n");
        assert_eq!(document.text(), "1. a\n\t1. b\n2. ");
        assert_eq!(selection.start as usize, document.text().len());

        document.reset();
        document.synchronize("\tIndented", 9, 9);
        document.synchronize_key_edit("\tIndented\n", 10, 10, "\n");
        assert_eq!(document.text(), "\tIndented\n\t");
        assert_style_coverage(&document);
    }

    #[test]
    fn list_buttons_keep_the_indent() {
        let document = indented("\tone\n\ttwo", 1, "bullet");
        assert_eq!(document.text(), "\t• one\n\ttwo");
        let mut document = RichComposeDocument::default();
        document.load("\t• one\n\t• two", 0, 0);
        document.format("number", "\t• one\n\t• two", 0, 12);
        assert_eq!(document.text(), "\t1. one\n\t2. two");
        document.format("number", "\t1. one\n\t2. two", 0, 14);
        assert_eq!(document.text(), "\tone\n\ttwo");
    }

    /// `marked` with its selection taken out: `[` is where it was started and `|` the caret.
    fn with_selection(marked: &str) -> (String, i32, i32) {
        let text = marked.replace(['[', '|'], "");
        let caret = marked.find('|').expect("a caret");
        let anchor = marked.find('[').unwrap_or(caret);
        let after = |at: usize, other: usize| to_i32(at - usize::from(other < at));
        (text, after(anchor, caret), after(caret, anchor))
    }

    #[test]
    fn list_and_quote_buttons_keep_the_caret_and_the_selection_on_their_text() {
        for (before, kind, after) in [
            // The caret stays where it is in the text.
            ("Buy milk|", "bullet", "• Buy milk|"),
            ("Buy milk|", "number", "1. Buy milk|"),
            ("Buy milk|", "quote", "│ Buy milk|"),
            ("Buy| milk\nEggs", "bullet", "• Buy| milk\nEggs"),
            ("One\n|Two", "quote", "One\n│ |Two"),
            // In an indent or a marker it goes behind the new marker.
            ("|Buy milk", "bullet", "• |Buy milk"),
            ("|\tone", "number", "\t1. |one"),
            ("|• one", "number", "1. |one"),
            ("•| one", "quote", "│ |one"),
            ("12|. one", "bullet", "• |one"),
            // An empty line becomes an empty item.
            ("|", "bullet", "• |"),
            ("One\n|", "number", "One\n1. |"),
            ("One\n|\nTwo", "bullet", "One\n• |\nTwo"),
            ("\t|", "bullet", "\t• |"),
            // Off again, and from one kind to another.
            ("• Buy| milk", "bullet", "Buy| milk"),
            ("|• Buy milk", "bullet", "|Buy milk"),
            ("• |", "bullet", "|"),
            ("\t• on|e", "bullet", "\ton|e"),
            ("│ on|e", "number", "1. on|e"),
            // Several lines, in either direction.
            ("[One\nTwo|", "bullet", "• [One\n• Two|"),
            ("|One\nTwo[", "bullet", "• |One\n• Two["),
            ("O[ne\nTw|o\nThree", "number", "1. O[ne\n2. Tw|o\nThree"),
            ("O|ne\nTw[o\nThree", "quote", "│ O|ne\n│ Tw[o\nThree"),
            ("[• One\n• T|wo", "number", "1. [One\n2. T|wo"),
            ("• O|ne\n• Tw[o", "bullet", "O|ne\nTw[o"),
            ("• One\n•[ Tw|o", "bullet", "• One\n[Tw|o"),
            // An empty line, or a line end, at the edge.
            ("[\nTwo|", "bullet", "• [\n• Two|"),
            ("[One\n|\nThree", "bullet", "• [One\n|\nThree"),
            ("[One\n\n|Three", "bullet", "• [One\n• \n|Three"),
            ("One[\nTwo|", "bullet", "• One[\n• Two|"),
            ("|One\n[Two", "bullet", "• |One\n[Two"),
            // The numbers around it change, also in how long they are.
            ("9. a\n• b|\n10. c", "number", "9. a\n10. b|\n11. c"),
            (
                "1. a\n\t• [b\n\t• c|\n2. d",
                "number",
                "1. a\n\t1. [b\n\t2. c|\n2. d",
            ),
        ] {
            let (text, anchor, cursor) = with_selection(before);
            let (changed, new_anchor, new_cursor) = with_selection(after);
            let placed = ComposeSelection {
                start: new_anchor,
                end: new_cursor,
            };
            let mut document = RichComposeDocument::default();
            document.load(&text, 0, 0);
            let selection = document.format(kind, &text, anchor, cursor);
            assert_eq!(document.text(), changed, "{before:?} {kind}");
            assert_eq!(selection, placed, "{before:?} {kind}");
            assert_eq!(document.selection(), placed, "{before:?} {kind}");
            assert_style_coverage(&document);

            let undone = document.history("undo").unwrap();
            assert_eq!(document.text(), text, "{before:?} {kind}");
            assert_eq!((undone.start, undone.end), (anchor, cursor), "{before:?}");
            assert_eq!(document.history("redo"), Some(placed), "{before:?} {kind}");
            assert_eq!(document.text(), changed, "{before:?} {kind}");
        }
    }

    #[test]
    fn list_buttons_keep_what_was_chosen_for_typing_next() {
        for text in ["", "One"] {
            let mut document = RichComposeDocument::default();
            let end = text.len() as i32;
            document.load(text, end, end);
            document.format("bold", text, end, end);
            document.format("align:center", text, end, end);
            let at = document.format("bullet", text, end, end);
            // The editor reports the caret back.
            let at = document.update_selection(at.start, at.end);
            let marks = document.active_marks();
            assert!(marks.bold && marks.list, "{text:?}");
            assert_eq!(marks.align, Alignment::Center, "{text:?}");
            let item = document.text().to_owned();
            document.synchronize_key_edit(&format!("{item}x"), at.end + 1, at.end + 1, "x");
            assert_eq!(document.text(), format!("• {text}x"));
            let marks = document.active_marks();
            assert!(marks.bold && marks.list, "{text:?}");
            assert_eq!(marks.align, Alignment::Center, "{text:?}");
            assert_style_coverage(&document);
        }
    }

    #[test]
    fn active_marks_tell_list_items_and_indent() {
        let mut document = RichComposeDocument::default();
        document.load("plain\n\t\t• item", 0, 0);
        document.update_selection(10, 10);
        let marks = document.active_marks();
        assert!(marks.list);
        assert_eq!(marks.indent, 2);
        document.update_selection(1, 1);
        assert!(!document.active_marks().list);
    }

    #[test]
    fn headings_go_out_as_heading_tags_and_reopen() {
        let mut document = RichComposeDocument::default();
        let text = "Title\nBody\n• item";
        document.load(text, 0, 0);
        document.format("heading:1", text, 2, 2);
        assert_eq!(document.paragraph_heading(0), 1);
        assert_eq!(document.active_marks().heading, 1);
        // List items stay body text.
        document.format("heading:2", text, 0, text.len() as i32);
        assert_eq!(document.paragraph_heading(0), 2);
        assert_eq!(document.paragraph_heading(6), 2);
        assert_eq!(document.paragraph_heading(11), 0);
        document.format("heading:2", text, 6, 6);
        assert_eq!(document.paragraph_heading(6), 0);
        let html = document.body_html().unwrap();
        assert_eq!(
            html,
            "<h2 style=\"margin:0\">Title</h2><div>Body</div><ul><li>item</li></ul>"
        );
        let mut reopened = RichComposeDocument::default();
        reopened.load_html(&html, text).unwrap();
        assert_eq!(reopened.paragraph_heading(0), 2);
        assert_eq!(reopened.paragraph_heading(6), 0);
        assert_eq!(reopened.body_html().unwrap(), html);
        assert_style_coverage(&reopened);
    }

    #[test]
    fn a_heading_keeps_alignment_indent_and_room_below() {
        let mut document = RichComposeDocument::default();
        document.load("\tTitle", 0, 0);
        document.format("align:center", "\tTitle", 2, 2);
        document.format("heading:3", "\tTitle", 2, 2);
        let html = document.body_html().unwrap();
        assert_eq!(
            html,
            "<h3 align=\"center\" style=\"margin:0;text-align:center;margin-left:40px\">Title</h3>"
        );
        let mut reopened = RichComposeDocument::default();
        reopened.load_html(&html, "\tTitle").unwrap();
        assert_eq!(reopened.body_html().unwrap(), html);
    }

    #[test]
    fn enter_at_the_end_of_a_heading_goes_on_in_body_text() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Title", 5, 5);
        document.format("heading:1", "Title", 5, 5);
        document.synchronize_key_edit("Title\n", 6, 6, "\n");
        assert_eq!(document.paragraph_heading(0), 1);
        assert_eq!(document.active_marks().heading, 0);
        document.synchronize_key_edit("Title\nBody", 10, 10, "");
        assert_eq!(document.paragraph_heading(6), 0);

        // In the middle of a text, too.
        let mut document = RichComposeDocument::default();
        document.synchronize("Title\nBody", 5, 5);
        document.format("heading:1", "Title\nBody", 5, 5);
        document.synchronize_key_edit("Title\n\nBody", 6, 6, "\n");
        assert_eq!(document.paragraph_heading(0), 1);
        assert_eq!(document.paragraph_heading(6), 0);
        assert_eq!(document.paragraph_heading(7), 0);
        // Enter inside a heading splits it into two.
        let mut document = RichComposeDocument::default();
        document.synchronize("Title", 2, 2);
        document.format("heading:1", "Title", 2, 2);
        document.synchronize_key_edit("Ti\ntle", 3, 3, "\n");
        assert_eq!(document.paragraph_heading(3), 1);
        assert_style_coverage(&document);
    }

    /// Enter at the end of a line with more below types a line end the text already has next
    /// to it: it goes in at the caret, so the line it starts takes the style typed there and
    /// not the line below it.
    #[test]
    fn enter_above_a_signature_goes_on_in_body_text() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Title\n-- \nSig", 5, 5);
        document.format("heading:1", "Title\n-- \nSig", 5, 5);
        document.synchronize_key_edit("Title\n\n-- \nSig", 6, 6, "\n");
        document.synchronize_key_edit("Title\nLine\n-- \nSig", 10, 10, "");
        assert_eq!(document.paragraph_heading(0), 1);
        assert_eq!(document.paragraph_heading(6), 0);
        assert_eq!(document.paragraph_heading(11), 0);
        let html = document.body_html().unwrap();
        assert!(!html.contains("<br></h1>"), "{html}");
        assert_eq!(
            html,
            "<h1 style=\"margin:0\">Title</h1><div>Line</div><div>--&nbsp;</div><div>Sig</div>"
        );
        assert_style_coverage(&document);
    }

    /// A draft saved before indents were kept wrote a tab as four no-break spaces, which read
    /// back as spaces. One with a line that starts with a tab, as pasted text has, still
    /// reopens with its formatting.
    #[test]
    fn a_draft_saved_before_indents_reopens_with_its_formatting() {
        let mut document = RichComposeDocument::default();
        document.synchronize("x\tPasted", 8, 8);
        document.format("bold", "x\tPasted", 2, 8);
        let html = document.body_html().unwrap();
        let older = html.replacen("<div>x", "<div>", 1);
        assert_ne!(older, html);
        let mut reopened = RichComposeDocument::default();
        reopened
            .load_html(&older, "\tPasted")
            .expect("the draft's own HTML, read the old way");
        assert_eq!(reopened.text(), "\tPasted");
        assert!(
            reopened
                .style_at(1)
                .is_some_and(|style| style.marks & BOLD != 0)
        );
    }

    /// A line more steps in than Indent goes goes out as far in as it does, and the draft
    /// reopens with its formatting.
    #[test]
    fn a_line_indented_past_the_deepest_step_reopens() {
        let text = format!("{}Deep\n{}• Item", "\t".repeat(10), "\t".repeat(9));
        let mut document = RichComposeDocument::default();
        document.synchronize(&text, 0, 0);
        let html = document.body_html().unwrap();
        assert!(
            html.contains(&format!("margin-left:{}px", MAX_INDENT * INDENT_PX)),
            "{html}"
        );
        let mut reopened = RichComposeDocument::default();
        reopened
            .load_html(&html, &text)
            .expect("the draft's own HTML");
        assert_eq!(reopened.text(), text);
    }

    /// Enter works on any line of a list, not only the last line of the message.
    #[test]
    fn enter_continues_and_leaves_a_list_with_text_below() {
        let enter = |text: &str, caret: usize| {
            let mut document = RichComposeDocument::default();
            document.synchronize(text, to_i32(caret), to_i32(caret));
            let entered = format!("{}\n{}", &text[..caret], &text[caret..]);
            let at = to_i32(caret + 1);
            let selection = document.synchronize_key_edit(&entered, at, at, "\n");
            assert_style_coverage(&document);
            (document.text().to_owned(), selection.start as usize)
        };
        assert_eq!(
            enter("• a\n• b", "• a".len()),
            ("• a\n• \n• b".to_owned(), "• a\n• ".len())
        );
        // The numbers below follow.
        assert_eq!(enter("1. a\n2. b", 4), ("1. a\n2. \n3. b".to_owned(), 8));
        // An empty nested item moves out as the next item of the list around it, numbered
        // as that list is, and the numbers below follow.
        assert_eq!(
            enter("1. a\n\t1. \n2. c", 9),
            ("1. a\n2. \n3. c".to_owned(), 8)
        );
        assert_eq!(
            enter("1. a\n\t• \n2. c", "1. a\n\t• ".len()),
            ("1. a\n2. \n3. c".to_owned(), 8)
        );
        // An indented paragraph's next line starts as far in.
        assert_eq!(
            enter("\tIndented\nSig", 9),
            ("\tIndented\n\t\nSig".to_owned(), 11)
        );
    }

    /// Enter in a list joined from two counts the second one on from the first, so the items
    /// above the caret get longer numbers, and the line end it typed moves with them.
    #[test]
    fn enter_in_a_list_joined_from_two_renumbers_the_items_above() {
        let first: String = (1..=9).map(|n| format!("{n}. item\n")).collect();
        for last in ["café", "東京"] {
            let text = format!("{first}1. {last}");
            let mut document = RichComposeDocument::default();
            document.synchronize(&text, to_i32(text.len()), to_i32(text.len()));
            let entered = format!("{text}\n");
            let at = to_i32(entered.len());
            let selection = document.synchronize_key_edit(&entered, at, at, "\n");
            assert_eq!(document.text(), format!("{first}10. {last}\n11. "));
            assert_eq!(selection.start as usize, document.text().len());
            assert_style_coverage(&document);
        }
    }

    /// An on-screen keyboard can type a line end without a key event, as Android's can, and
    /// it ends a heading as Enter does.
    #[test]
    fn a_line_end_typed_without_a_key_ends_a_heading_too() {
        let mut document = RichComposeDocument::default();
        document.synchronize("Title\nBody", 5, 5);
        document.format("heading:1", "Title\nBody", 5, 5);
        document.synchronize_key_edit("Title\n\nBody", 6, 6, "");
        assert_eq!(document.paragraph_heading(0), 1);
        assert_eq!(document.paragraph_heading(6), 0);
        assert_eq!(document.paragraph_heading(7), 0);
        assert_style_coverage(&document);
    }

    /// A heading in a list item, which stays body text, or body text for body text, changes
    /// nothing, so it leaves nothing to undo and the draft as it was.
    #[test]
    fn a_heading_that_changes_nothing_leaves_nothing_to_undo() {
        let mut document = RichComposeDocument::default();
        let text = "Body\n• item";
        document.load(text, 0, 0);
        document.mark_saved();
        document.format("heading:1", text, to_i32(text.len()), to_i32(text.len()));
        assert_eq!(document.paragraph_heading(5), 0);
        document.format("heading:0", text, 1, 1);
        assert_eq!(document.paragraph_heading(0), 0);
        assert!(!document.changed_since_saved());
        assert!(document.history("undo").is_none());
    }

    #[test]
    fn a_horizontal_line_goes_in_on_its_own_line_and_reopens() {
        let mut document = RichComposeDocument::default();
        document.load("Above", 0, 0);
        let selection = document.format("rule", "Above", 5, 5);
        assert_eq!(document.text(), "Above\n\u{fffc}\n");
        assert_eq!(selection.start as usize, document.text().len());
        let html = document.body_html().unwrap();
        assert!(html.contains("<hr style="), "{html}");
        let mut reopened = RichComposeDocument::default();
        assert!(
            reopened.load_html(&html, document.text()).is_some(),
            "{html}"
        );
        assert_eq!(reopened.text(), document.text());
        assert_style_coverage(&reopened);
    }

    #[test]
    fn pasted_nested_lists_keep_their_indent() {
        let (text, _) = crate::compose_paste::styled_text(
            "<ul><li>a<ul><li>b</li></ul></li><li>c</li></ul>",
            &CharacterStyle::default(),
        )
        .unwrap();
        assert_eq!(text, "• a\n\t• b\n• c");
    }
}
