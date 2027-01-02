mod glyph_images;
mod paragraphs;
use crate::rich_compose::paragraph::{self, valid_offset};
use glyph_images::GlyphImages;
pub(crate) use paragraphs::UI_FONT_FAMILY;
use paragraphs::{Paragraphs, Squiggle, replace_changed_lines};

use crate::message_appearance::EmailAppearance;
use crate::renderer::LayoutPicture;
use crate::rich_compose::{
    Alignment, BOLD, CODE, CharacterStyle, ComposeSelection, Embed, Followed, FontFamily, ITALIC,
    InlineImage, LayoutBlock, OBJECT_PLACEHOLDER, Rgb, RichComposeDocument, STRIKE, UNDERLINE,
};
use cosmic_text::{
    Action, Affinity, Attrs, Buffer, BufferLine, CacheKey, Color as CosmicColor, Cursor, Edit,
    Editor, Family, FontSystem, LayoutGlyph, Metrics, Motion, PhysicalGlyph, Renderer, Scroll,
    Selection, Style, SwashContent, SwashImage, UnderlineStyle, Weight, Wrap, fontdb::Source,
};
use i_slint_core::{
    items::{DrawnText, TextCursorAffinity},
    lengths::{LogicalPoint, LogicalRect, LogicalSize},
};
use slint::{Color, Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
    ops::{Deref, DerefMut, Range, RangeInclusive},
    rc::{Rc, Weak},
    sync::Arc,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const FONT_SIZE_LOGICAL: f32 = 13.0;
const LINE_HEIGHT_LOGICAL: f32 = 18.0;
pub(crate) const UI_FONT_DATA: &[u8] = include_bytes!(
    "../resources/fonts/google-sans-flex/GoogleSansFlex-VariableFont_slnt,wdth,wght.ttf"
);
/// The text is painted in tiles two plain lines tall. A letter changes one or two of them, and
/// Slint paints no more of the window again than the tiles that changed.
const TILE_HEIGHT_LOGICAL: f32 = 2.0 * LINE_HEIGHT_LOGICAL;
/// How many tiles are kept beyond each edge of the view, so a scroll has them ready to draw.
const TILE_OVERSCAN: u32 = 5;
/// How soon a second click or tap counts as a double one, and how far from the first one. A finger
/// is slower and less exact than a mouse, and has as much as in the app's other text fields.
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(450);
pub(crate) const DOUBLE_TAP_INTERVAL: Duration = i_slint_core::input::DEFAULT_CLICK_INTERVAL;
const MULTI_CLICK_DISTANCE: f32 = 5.0;
const MULTI_TAP_DISTANCE: f32 = i_slint_core::input::TAP_DISTANCE;
/// What an object's place holds in the layout: a zero-width space as wide and tall as the image
/// or layout block, which then wraps, lines up and takes the caret as text does. It's as long as
/// the object placeholder, so places in the text stay the same.
const OBJECT_SPACE: &str = "\u{200b}";
const _: () = assert!(OBJECT_SPACE.len() == OBJECT_PLACEHOLDER.len_utf8());

/// The most memory the pictures of a message's layout blocks take together. Those past it are
/// painted smaller and shown stretched.
const LAYOUT_PICTURE_BYTES: usize = 64 * 1024 * 1024;

/// Layout blocks painted at the width the text lays out in, by block, width, scale and
/// alignment.
type LayoutPictures = HashMap<(u64, u32, u32, Alignment), Arc<LayoutPicture>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComposeEditorStyle {
    pub text: Color,
    pub link: Color,
    pub selection: Color,
    pub selected_text: Color,
    /// The wavy line under misspelled words.
    pub misspelling: Color,
    /// All text in the fixed-width font, as plain text shows when that's
    /// chosen in Settings (#544), whatever font its formatting names.
    pub fixed_width: bool,
    /// The colors layout blocks show in, as messages do (#549).
    pub(crate) layout_colors: EmailAppearance,
}

#[derive(Clone)]
pub struct RenderedComposeTile {
    pub image: Image,
    pub y: f32,
    pub height: f32,
    /// A hash of what it shows.
    content: u64,
}

pub struct RenderedComposeEditor {
    pub tiles: Vec<RenderedComposeTile>,
    pub content_height: f32,
    pub caret_x: f32,
    pub caret_y: f32,
    pub caret_height: f32,
    /// Where the selected image or layout block shows, when the selection is one of those: its
    /// left, top, width and height.
    pub object_box: Option<[f32; 4]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LayoutKey {
    revision: u64,
    physical_width: u32,
    scale_bits: u32,
    text_color: u32,
    link_color: u32,
    fixed_width: bool,
    layout_colors: EmailAppearance,
}

/// Retained cosmic-text layout and raster cache for the composer body.
///
/// The editor owns the only visible text layout. Slint's transparent TextInput
/// remains focused for native IME and clipboard behavior, but all visible text,
/// selection highlighting, hit-testing, and caret geometry come from here.
pub struct CosmicComposeEditor {
    font_system: FontSystem,
    glyphs: GlyphImages,
    editor: Editor<'static>,
    layout_key: Option<LayoutKey>,
    paint_colors: Option<(u32, u32)>,
    paragraphs: Paragraphs,
    rendered_selection: Option<(i32, i32)>,
    content_height_physical: f32,
    tiles: BTreeMap<u32, RenderedComposeTile>,
    /// What shows may have changed since `tiles` were painted.
    tiles_stale: bool,
    /// Misspelled words as byte ranges of the document at `misspellings_revision`, and the
    /// lines drawn under them as the cached tiles show them.
    misspellings: Vec<Range<usize>>,
    misspellings_revision: u64,
    /// A misspelled word found at the caret: the word being typed, marked once the caret
    /// leaves it.
    held_misspelling: Option<Range<usize>>,
    squiggles: Vec<Squiggle>,
    squiggle_color: u32,
    squiggles_stale: bool,
    pointer_down: bool,
    /// Whether that began with a "hold", see [`Self::handle_pointer`].
    holds: bool,
    last_pointer_down: Option<(Instant, f32, f32)>,
    click_count: u8,
    /// What the press selected at once, which a drag goes on from.
    pressed: Option<PressedSelection>,
    /// The images and layout blocks the layout shows, by the slot their space's metadata names.
    layout_objects: Vec<LaidOutObject>,
    /// Images decoded at the size they're shown, premultiplied RGBA, by image and size: only
    /// the size each shows at now.
    image_pixels: HashMap<(u64, u32, u32), Arc<[u8]>>,
    /// The layout blocks in `layout_picture_colors`: only those the layout shows.
    layout_pictures: LayoutPictures,
    layout_picture_colors: Option<EmailAppearance>,
}

/// What an object's space in the layout shows.
enum LaidOutObject {
    Image(Arc<InlineImage>),
    /// The picture of the layout block with this id, lined up as its paragraph.
    Layout(u64, Alignment, Arc<LayoutPicture>),
}

/// Construct the font database only when a composer action needs its surface.
/// Most sessions reach the mailbox without opening the composer.
#[derive(Default)]
pub struct LazyComposeEditor(OnceCell<CosmicComposeEditor>);

impl LazyComposeEditor {
    /// The document owns text, selection and undo history independently.
    pub fn release(&mut self) {
        self.0.take();
    }

    /// Where `editor` shows its text, for the transparent TextInput over it, and whether what is
    /// pasted there keeps its formatting.
    pub fn drawn_text(
        editor: &Rc<RefCell<Self>>,
        keeps_formatting: impl Fn() -> bool + 'static,
    ) -> Rc<dyn DrawnText> {
        Rc::new(EditorText(Rc::downgrade(editor), keeps_formatting))
    }
}

impl Deref for LazyComposeEditor {
    type Target = CosmicComposeEditor;

    fn deref(&self) -> &Self::Target {
        self.0.get_or_init(CosmicComposeEditor::default)
    }
}

impl DerefMut for LazyComposeEditor {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.get_or_init(CosmicComposeEditor::default);
        self.0.get_mut().expect("compose editor was initialized")
    }
}

/// The text of an editor, as long as there is one, and whether it keeps the formatting of what
/// is pasted.
struct EditorText<F>(Weak<RefCell<LazyComposeEditor>>, F);

impl<F: Fn() -> bool> DrawnText for EditorText<F> {
    fn cursor_and_anchor(&self) -> Option<(LogicalRect, LogicalRect)> {
        let editor = self.0.upgrade()?;
        let editor = editor.try_borrow().ok()?;
        editor.0.get()?.cursor_and_anchor()
    }

    fn cursor_rect_for_byte_offset(
        &self,
        byte_offset: usize,
        affinity: TextCursorAffinity,
    ) -> Option<LogicalRect> {
        let editor = self.0.upgrade()?;
        let editor = editor.try_borrow().ok()?;
        let affinity = Affinity::from_after(affinity == TextCursorAffinity::NextCharacter);
        editor.0.get()?.cursor_rect_at(byte_offset, affinity)
    }

    fn byte_offset_for_position(&self, position: LogicalPoint) -> Option<usize> {
        let editor = self.0.upgrade()?;
        let editor = editor.try_borrow().ok()?;
        editor.0.get()?.offset_at(position)
    }

    fn pastes_formatting(&self) -> bool {
        (self.1)()
    }
}

impl Default for CosmicComposeEditor {
    fn default() -> Self {
        // FontSystem::new with the UI's Han fallback ahead of cosmic-text's,
        // which picks a single family by the system language.
        let mut db = crate::installed_fonts::system_fonts();
        db.set_monospace_family("Noto Sans Mono");
        db.set_sans_serif_family("Open Sans");
        db.set_serif_family("DejaVu Serif");
        let locale = crate::platform::system_language().unwrap_or_else(|| "en-US".to_owned());
        let fallback = crate::han_fallback::ComposeFallback::new(&locale);
        let mut font_system = FontSystem::new_with_locale_and_db_and_fallback(locale, db, fallback);
        // The composer is rasterized by cosmic-text rather than Slint, so it
        // must register the same bundled UI font independently. System fonts
        // remain available as fallbacks for glyphs outside the font's coverage.
        // The bytes already live in the executable for Slint. Share them with
        // fontdb instead of copying the 4 MiB font into the heap.
        font_system
            .db_mut()
            .load_font_source(Source::Binary(Arc::new(UI_FONT_DATA)));
        // The fonts the composer offers by name, without loading them again.
        crate::installed_fonts::remember(font_system.db());
        // On a phone, which offers no fonts by name, serif and fixed-width text
        // shows in the UI font.
        if crate::platform::composer_fonts().is_none() {
            choose_generic_families(font_system.db_mut());
        }
        Self::with_fonts(font_system)
    }
}

impl CosmicComposeEditor {
    fn with_fonts(mut font_system: FontSystem) -> Self {
        let buffer = Buffer::new(
            &mut font_system,
            Metrics::new(FONT_SIZE_LOGICAL, LINE_HEIGHT_LOGICAL),
        );
        Self {
            font_system,
            glyphs: GlyphImages::default(),
            editor: Editor::new(buffer),
            layout_key: None,
            paint_colors: None,
            paragraphs: Paragraphs::default(),
            rendered_selection: None,
            content_height_physical: LINE_HEIGHT_LOGICAL,
            tiles: BTreeMap::new(),
            tiles_stale: false,
            misspellings: Vec::new(),
            misspellings_revision: 0,
            held_misspelling: None,
            squiggles: Vec::new(),
            squiggle_color: 0,
            squiggles_stale: false,
            pointer_down: false,
            holds: false,
            last_pointer_down: None,
            click_count: 0,
            pressed: None,
            layout_objects: Vec::new(),
            image_pixels: HashMap::new(),
            layout_pictures: HashMap::new(),
            layout_picture_colors: None,
        }
    }

    pub fn reset(&mut self) {
        self.layout_key = None;
        self.paint_colors = None;
        self.paragraphs = Paragraphs::default();
        self.rendered_selection = None;
        self.tiles.clear();
        self.misspellings.clear();
        self.held_misspelling = None;
        self.squiggles.clear();
        self.squiggles_stale = false;
        self.pointer_down = false;
        self.last_pointer_down = None;
        self.click_count = 0;
        self.pressed = None;
        // Layout blocks' pictures are as large as the window is wide.
        self.layout_objects.clear();
        self.layout_pictures.clear();
    }

    /// Underline `ranges`, the misspelled words of the document as it was at `revision`.
    /// They follow later edits; a word an edit changes loses its line until it is checked
    /// again. A newly found word at the caret is the word being typed, and waits for the caret
    /// to leave it.
    pub fn set_misspellings(
        &mut self,
        document: &RichComposeDocument,
        revision: u64,
        ranges: Vec<Range<usize>>,
    ) {
        self.follow_misspellings(document);
        let caret = collapsed_caret(document.selection());
        let mut misspellings = Vec::with_capacity(ranges.len());
        let mut held = None;
        for range in ranges {
            let Some(range) = follow_word(document, revision, range) else {
                continue;
            };
            let shown = self.misspellings.contains(&range);
            if !shown && caret.is_some_and(|caret| range.start <= caret && caret <= range.end) {
                held = Some(range);
            } else {
                misspellings.push(range);
            }
        }
        if misspellings != self.misspellings {
            self.misspellings = misspellings;
            self.squiggles_stale = true;
        }
        self.held_misspelling = held;
    }

    /// Stop underlining `word` anywhere in the document, as one the user accepted.
    pub fn accept_word(&mut self, document: &RichComposeDocument, word: &str) {
        self.follow_misspellings(document);
        let text = document.text();
        let is_word = |range: &Range<usize>| text.get(range.clone()) == Some(word);
        let before = self.misspellings.len();
        self.misspellings.retain(|range| !is_word(range));
        if self.misspellings.len() != before {
            self.squiggles_stale = true;
        }
        if self.held_misspelling.as_ref().is_some_and(is_word) {
            self.held_misspelling = None;
        }
    }

    /// The underlined word the caret is in or at the edge of.
    pub fn misspelling_at_caret(&mut self, document: &RichComposeDocument) -> Option<Range<usize>> {
        self.follow_misspellings(document);
        let caret = usize::try_from(document.selection().end).ok()?;
        self.misspellings
            .iter()
            .find(|range| range.start <= caret && caret <= range.end)
            .cloned()
    }

    /// The selection of the image at a point of the editor, in logical pixels, as last
    /// rendered.
    pub fn image_selection_at(
        &self,
        x: f32,
        y: f32,
        scale_factor: f32,
    ) -> Option<ComposeSelection> {
        let scale_factor = scale_factor.max(1.0);
        let (line, image) = self.image_at(x * scale_factor, y * scale_factor)?;
        let offset = |index| self.paragraphs.document_offset(Cursor::new(line, index));
        Some(ComposeSelection {
            start: offset(image.start),
            end: offset(image.end),
        })
    }

    /// The underlined word at a point of the editor, in logical pixels, as last rendered.
    pub fn misspelling_at(&self, x: f32, y: f32, scale_factor: f32) -> Option<Range<usize>> {
        self.squiggle_at(x, y, scale_factor)
            .map(|squiggle| squiggle.start..squiggle.end)
    }

    /// The bottom of the line of the underlined word at a point of the editor, in logical
    /// pixels, where a menu for the word opens without covering it.
    pub fn misspelling_line_bottom(&self, x: f32, y: f32, scale_factor: f32) -> Option<f32> {
        self.squiggle_at(x, y, scale_factor)
            .map(|squiggle| squiggle.bottom / scale_factor.max(1.0))
    }

    fn squiggle_at(&self, x: f32, y: f32, scale_factor: f32) -> Option<&Squiggle> {
        let (x, y) = (x * scale_factor.max(1.0), y * scale_factor.max(1.0));
        self.squiggles.iter().find(|squiggle| {
            (squiggle.left..=squiggle.right).contains(&x)
                && (squiggle.top..=squiggle.bottom).contains(&y)
        })
    }

    /// Move the underlined words to where the edits since they were found left them, and mark
    /// a held word once the caret is off it.
    fn follow_misspellings(&mut self, document: &RichComposeDocument) {
        let revision = document.revision();
        if revision != self.misspellings_revision {
            if !self.misspellings.is_empty() {
                self.squiggles_stale = true;
            }
            self.misspellings = std::mem::take(&mut self.misspellings)
                .into_iter()
                .filter_map(|range| follow_word(document, self.misspellings_revision, range))
                .collect();
            self.held_misspelling = self
                .held_misspelling
                .take()
                .and_then(|range| follow_word(document, self.misspellings_revision, range));
            self.misspellings_revision = revision;
        }
        let caret = collapsed_caret(document.selection());
        if let Some(held) = self
            .held_misspelling
            .take_if(|held| !caret.is_some_and(|caret| held.start <= caret && caret <= held.end))
        {
            let at = self
                .misspellings
                .partition_point(|range| range.start < held.start);
            self.misspellings.insert(at, held);
            self.squiggles_stale = true;
        }
    }

    /// Says where the cursor shows in what is being composed, in bytes from its start, and else at
    /// its end.
    pub fn put_cursor_in_preedit(&mut self, cursor: Option<usize>) {
        if self.paragraphs.cursor_in_preedit != cursor {
            self.paragraphs.cursor_in_preedit = cursor;
            self.rendered_selection = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        document: &RichComposeDocument,
        selection: ComposeSelection,
        logical_width: f32,
        viewport_height: f32,
        scroll_y: f32,
        scale_factor: f32,
        style: ComposeEditorStyle,
        preedit_text: &str,
    ) -> RenderedComposeEditor {
        let timing_start = crate::renderer::render_timings_enabled().then(Instant::now);
        let scale_factor = scale_factor.max(1.0);
        let relaid_out = self.ensure_layout(
            document,
            selection,
            logical_width,
            scale_factor,
            style,
            preedit_text,
        );
        let paint_colors = (
            style.selection.as_argb_encoded(),
            style.selected_text.as_argb_encoded(),
        );
        if self.paint_colors != Some(paint_colors) {
            let selection_painted = self
                .rendered_selection
                .is_some_and(|(start, end)| start != end)
                || selection.start != selection.end;
            self.tiles_stale |= selection_painted;
            self.paint_colors = Some(paint_colors);
        }
        self.set_selection(selection);
        self.editor.shape_as_needed(&mut self.font_system, false);
        self.follow_misspellings(document);
        if relaid_out || self.squiggles_stale {
            self.squiggles_stale = false;
            let squiggles = self
                .editor
                .with_buffer(|buffer| self.paragraphs.squiggles(buffer, &self.misspellings));
            if squiggles != self.squiggles {
                self.squiggles = squiggles;
                self.tiles_stale = true;
            }
        }
        let squiggle_color = style.misspelling.as_argb_encoded();
        if squiggle_color != self.squiggle_color {
            self.tiles_stale |= !self.squiggles.is_empty();
            self.squiggle_color = squiggle_color;
        }

        let (caret_x, caret_y, caret_height) = self.caret_geometry(scale_factor);
        let tile_height = (TILE_HEIGHT_LOGICAL * scale_factor).ceil().max(1.0) as u32;
        let wanted = crate::renderer::desired_tile_range(
            scroll_y * scale_factor,
            viewport_height * scale_factor,
            self.content_height_physical,
            tile_height as f32,
            TILE_OVERSCAN,
        );
        self.tiles.retain(|index, _| wanted.contains(index));
        let mut new_tiles = 0;
        let mut paint_time = Duration::ZERO;
        if self.tiles_stale || wanted.clone().any(|index| !self.tiles.contains_key(&index)) {
            let paint_start = timing_start.map(|_| Instant::now());
            new_tiles = self.paint_tiles(wanted, tile_height, scale_factor, style);
            self.tiles_stale = false;
            if let Some(paint_start) = paint_start {
                paint_time = paint_start.elapsed();
            }
        }

        let object_box = (document.selected_image().is_some()
            || document.selected_layout().is_some())
        .then(|| self.object_box(selection, scale_factor))
        .flatten();
        let rendered = RenderedComposeEditor {
            tiles: self.tiles.values().cloned().collect(),
            content_height: self.content_height_physical / scale_factor,
            caret_x,
            caret_y,
            caret_height,
            object_box,
        };
        if let Some(timing_start) = timing_start {
            let tile_bytes = self
                .tiles
                .values()
                .map(|tile| {
                    let size = tile.image.size();
                    u64::from(size.width) * u64::from(size.height) * 4
                })
                .sum::<u64>();
            eprintln!(
                "compose cpu frame: total={:.2}ms layout={} new_tiles={new_tiles} paint={:.2}ms retained_tiles={} retained_tile_bytes={tile_bytes}",
                timing_start.elapsed().as_secs_f64() * 1000.0,
                u8::from(relaid_out),
                paint_time.as_secs_f64() * 1000.0,
                self.tiles.len(),
            );
        }
        rendered
    }

    /// Moves the cursor and the selection by a press at `x`, `y` and what follows it: "down",
    /// "move" and "up", or "cancel". In a text of iOS a finger's press is a "touch", which leaves
    /// the selection alone that it is on. One that Android has held is a "hold", which selects the
    /// word there. With `touch` a finger does it and not a mouse.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_pointer(
        &mut self,
        document: &RichComposeDocument,
        selection: ComposeSelection,
        logical_width: f32,
        scale_factor: f32,
        style: ComposeEditorStyle,
        preedit_text: &str,
        x: f32,
        y: f32,
        kind: &str,
        shift: bool,
        touch: bool,
        waited: Duration,
    ) -> Option<ComposeSelection> {
        let scale_factor = scale_factor.max(1.0);
        self.ensure_layout(
            document,
            selection,
            logical_width,
            scale_factor,
            style,
            preedit_text,
        );
        self.set_selection(selection);
        self.editor.shape_as_needed(&mut self.font_system, false);

        self.holds = kind == "hold" || (kind == "move" && self.holds);
        // The line beside it takes a press in the margin, but no picture or selection there does.
        let in_margin = x < 0.0 || y < 0.0;
        let x_physical = (x.max(0.0) * scale_factor).round() as i32;
        let mut y_physical = (y.max(0.0) * scale_factor).round() as i32;
        if self.holds {
            y_physical = self.held_height(y_physical as f32) as i32;
        }
        let drag = Action::Drag {
            x: x_physical,
            y: y_physical,
        };
        match kind {
            "down" | "touch" | "hold" => {
                self.pointer_down = true;
                self.click_count = self.next_click_count(x, y, touch, waited);
                self.pressed = None;
                if kind == "touch"
                    && self.click_count == 1
                    && !in_margin
                    && self.is_on_selection(x_physical as f32, y_physical as f32)
                {
                    self.pointer_down = false;
                    return None;
                }
                let press = if shift {
                    drag
                } else {
                    Action::Click {
                        x: x_physical,
                        y: y_physical,
                    }
                };
                self.paragraphs
                    .pointer(&mut self.editor, &mut self.font_system, press);
                if !shift {
                    // A click on an image selects it, as other editors select pictures.
                    let (x, y) = (x_physical as f32, y_physical as f32);
                    let image = self.image_at(x, y).filter(|_| !in_margin);
                    let holds_word = kind == "hold" && self.is_on_text(x, y);
                    self.pressed = match (self.click_count, image) {
                        (1 | 2, Some((line, image))) => {
                            Some(PressedSelection::of(SelectBy::Characters, line, image))
                        }
                        (1, None) if !holds_word => None,
                        (1 | 2, None) => Some(self.span_at_cursor(SelectBy::Words, touch)),
                        _ => Some(self.span_at_cursor(SelectBy::Paragraphs, touch)),
                    };
                    if let Some(pressed) = self.pressed {
                        self.select(pressed.start, pressed.end);
                    }
                }
            }
            "move" if self.pointer_down => {
                self.paragraphs
                    .pointer(&mut self.editor, &mut self.font_system, drag);
                if let Some(pressed) = self.pressed {
                    let (anchor, cursor) =
                        pressed.dragged_to(self.span_at_cursor(pressed.by, touch));
                    self.select(anchor, cursor);
                }
            }
            "up" | "cancel" => {
                self.pointer_down = false;
                return None;
            }
            _ => return None,
        }

        Some(self.selection_from_editor())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_navigation(
        &mut self,
        document: &RichComposeDocument,
        selection: ComposeSelection,
        logical_width: f32,
        scale_factor: f32,
        style: ComposeEditorStyle,
        preedit_text: &str,
        key: &str,
        control: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    ) -> Option<ComposeSelection> {
        if !preedit_text.is_empty() {
            return None;
        }
        let motion = navigation_motion(key, control, alt, meta)?;
        let scale_factor = scale_factor.max(1.0);
        self.ensure_layout(
            document,
            selection,
            logical_width,
            scale_factor,
            style,
            preedit_text,
        );
        self.set_selection(selection);
        self.editor.shape_as_needed(&mut self.font_system, false);

        if shift {
            if self.editor.selection() == Selection::None {
                self.editor
                    .set_selection(Selection::Normal(self.editor.cursor()));
            }
        } else if let Some((start, end)) = self.editor.selection_bounds() {
            let collapse_to_start = matches!(
                motion,
                Motion::Left
                    | Motion::LeftWord
                    | Motion::Previous
                    | Motion::PreviousWord
                    | Motion::Up
                    | Motion::Home
                    | Motion::SoftHome
                    | Motion::ParagraphStart
                    | Motion::BufferStart
                    | Motion::PageUp
            );
            let edge = match motion {
                Motion::Left | Motion::Right | Motion::LeftWord | Motion::RightWord => {
                    self.editor.with_buffer(|buffer| {
                        paragraphs::selection_edge(buffer, start, end, collapse_to_start)
                    })
                }
                _ if collapse_to_start => start,
                _ => end,
            };
            self.editor.set_cursor(edge);
            self.editor.set_selection(Selection::None);
            // Left and Right only collapse a selection. The other moves go on
            // from the edge they head toward, as text fields do: End from a
            // selection reaches the end of the line.
            if matches!(
                motion,
                Motion::Left | Motion::Right | Motion::Previous | Motion::Next
            ) {
                return Some(self.selection_from_editor());
            }
        } else {
            self.editor.set_selection(Selection::None);
        }

        self.paragraphs
            .navigate(&mut self.editor, &mut self.font_system, motion);
        if !shift {
            self.editor.set_selection(Selection::None);
        }
        Some(self.selection_from_editor())
    }

    fn ensure_layout(
        &mut self,
        document: &RichComposeDocument,
        selection: ComposeSelection,
        logical_width: f32,
        scale_factor: f32,
        style: ComposeEditorStyle,
        preedit_text: &str,
    ) -> bool {
        let physical_width = (logical_width.max(1.0) * scale_factor).ceil().max(1.0) as u32;
        let text = document.text();
        let key = LayoutKey {
            revision: document.revision(),
            physical_width,
            scale_bits: scale_factor.to_bits(),
            text_color: style.text.as_argb_encoded(),
            link_color: style.link.as_argb_encoded(),
            fixed_width: style.fixed_width,
            layout_colors: style.layout_colors,
        };
        let preedit_offset = valid_offset(text, selection.end);
        if self.layout_key == Some(key)
            && &self.paragraphs.text[self.paragraphs.preedit.clone()] == preedit_text
            && (preedit_text.is_empty() || self.paragraphs.preedit.start == preedit_offset)
        {
            return false;
        }

        let metrics = Metrics::new(
            FONT_SIZE_LOGICAL * scale_factor,
            LINE_HEIGHT_LOGICAL * scale_factor,
        );
        let family = if style.fixed_width {
            Family::Monospace
        } else {
            Family::Name(UI_FONT_FAMILY)
        };
        let default_attrs = Attrs::new().family(family).color(cosmic_color(style.text));
        let look = TextLook {
            dark: luminance(style.text) > 0.5,
            metrics,
            link: cosmic_color(style.link),
            width: physical_width as f32,
            fixed_width: style.fixed_width,
        };
        // The same block is another picture in other colors, or at another width or scale.
        if self.layout_picture_colors != Some(style.layout_colors) {
            self.layout_pictures.clear();
            self.layout_picture_colors = Some(style.layout_colors);
            self.tiles.clear();
        }
        if self.layout_key.is_none_or(|last| {
            (last.physical_width, last.scale_bits) != (key.physical_width, key.scale_bits)
        }) {
            self.tiles.clear();
        }
        let mut objects = Vec::new();
        let mut shown = Vec::new();
        let pictures = &mut self.layout_pictures;
        pictures.retain(|(_, width, scale, _), _| {
            (*width, *scale) == (key.physical_width, key.scale_bits)
        });
        // The blocks still to paint share the room the others leave. When that is little, all
        // of them are painted anew.
        let mut unpainted = document
            .layouts()
            .filter(|block| !pictures.keys().any(|(id, ..)| *id == block.id))
            .count();
        let left = LAYOUT_PICTURE_BYTES.saturating_sub(picture_bytes(pictures));
        if unpainted > 0 && left / unpainted < LAYOUT_PICTURE_BYTES / document.layouts().count() / 4
        {
            pictures.clear();
            unpainted = document.layouts().count();
        }
        let mut picture = |block: &LayoutBlock, align: Alignment| {
            let key = (block.id, physical_width, scale_factor.to_bits(), align);
            shown.push(key);
            if let Some(picture) = pictures.get(&key) {
                return Arc::clone(picture);
            }
            pictures.retain(|(id, ..), _| *id != block.id);
            let left = LAYOUT_PICTURE_BYTES.saturating_sub(picture_bytes(pictures));
            let room = left / unpainted.max(1);
            unpainted = unpainted.saturating_sub(1);
            let colors = style.layout_colors;
            let picture = layout_picture(block, align, logical_width, scale_factor, colors, room);
            pictures.insert(key, Arc::clone(&picture));
            picture
        };
        let spans = rich_spans(
            document,
            preedit_offset,
            preedit_text,
            &default_attrs,
            look,
            &mut objects,
            &mut picture,
        );
        self.layout_pictures.retain(|key, _| shown.contains(key));
        let lines = self.paragraphs.lines(
            &spans,
            &default_attrs,
            preedit_offset..preedit_offset + preedit_text.len(),
            |start| document.paragraph_style(start),
            |start| document.line_is_rtl(start),
        );
        let font_system = &mut self.font_system;
        self.editor.with_buffer_mut(|buffer| {
            buffer.set_metrics_and_size(metrics, Some(physical_width as f32), None);
            buffer.set_wrap(Wrap::WordOrGlyph);
            // Shaping costs grow with the whole draft, including a reply's
            // quoted text, so only the paragraphs an edit changed are replaced.
            let replaced = replace_changed_lines(buffer, lines);
            buffer.set_scroll(Scroll::default());
            // cosmic-text does not count a new line as out of date, so its
            // lazy pass would skip it: lay the replaced lines out here.
            for line in replaced {
                buffer.line_layout(font_system, line);
            }
            buffer.set_redraw(true);
        });
        self.editor.shape_as_needed(&mut self.font_system, false);
        self.content_height_physical = self.editor.with_buffer(|buffer| {
            buffer
                .layout_runs()
                .map(|run| run.line_top + run.line_height)
                .fold(metrics.line_height, f32::max)
        });
        self.layout_key = Some(key);
        self.image_pixels.retain(|(id, _, _), _| {
            objects
                .iter()
                .any(|object| matches!(object, LaidOutObject::Image(image) if image.id == *id))
        });
        self.layout_objects = objects;
        self.rendered_selection = None;
        self.tiles_stale = true;
        true
    }

    fn set_selection(&mut self, selection: ComposeSelection) {
        if self.rendered_selection == Some((selection.start, selection.end)) {
            return;
        }
        // Moving the caret alone changes nothing the tiles show.
        self.tiles_stale |= selection.start != selection.end
            || self
                .rendered_selection
                .is_some_and(|(start, end)| start != end);
        self.paragraphs
            .restore(&mut self.editor, selection.start, selection.end);
        self.rendered_selection = Some((selection.start, selection.end));
    }

    fn selection_from_editor(&self) -> ComposeSelection {
        let cursor = self.paragraphs.document_offset(self.editor.cursor());
        match self.editor.selection() {
            Selection::None => ComposeSelection {
                start: cursor,
                end: cursor,
            },
            Selection::Normal(anchor) => ComposeSelection {
                start: self.paragraphs.document_offset(anchor),
                end: cursor,
            },
            Selection::Line(_) | Selection::Word(_) => self.editor.selection_bounds().map_or(
                ComposeSelection {
                    start: cursor,
                    end: cursor,
                },
                |(start, end)| ComposeSelection {
                    start: self.paragraphs.document_offset(start),
                    end: self.paragraphs.document_offset(end),
                },
            ),
        }
    }

    /// What a double click takes at the cursor, or its paragraph, or only the cursor by characters.
    fn span_at_cursor(&self, by: SelectBy, touch: bool) -> PressedSelection {
        let cursor = self.editor.cursor();
        let range = self.editor.with_buffer(|buffer| {
            let paragraph = buffer.lines.get(cursor.line).map_or("", BufferLine::text);
            match by {
                SelectBy::Characters => cursor.index..cursor.index,
                SelectBy::Words => {
                    let row = |affinity| {
                        paragraphs::caret_row(buffer, Cursor { affinity, ..cursor })
                            .map(|(_, run)| run.line_top)
                    };
                    let wraps = touch && row(Affinity::Before) != row(Affinity::After);
                    word_at(paragraph, cursor.index, cursor.affinity, touch, wraps)
                }
                SelectBy::Paragraphs => 0..paragraph.len(),
            }
        });
        PressedSelection::of(by, cursor.line, range)
    }

    /// Selects from `anchor` to `cursor`, either way round.
    fn select(&mut self, anchor: Cursor, cursor: Cursor) {
        self.editor.set_cursor(cursor);
        let selection = if place(anchor) == place(cursor) {
            Selection::None
        } else {
            Selection::Normal(anchor)
        };
        self.editor.set_selection(selection);
    }

    /// Where the caret shows at `cursor` and how high it is, in physical pixels.
    fn caret_at(&self, cursor: Cursor) -> Option<(f32, f32, f32)> {
        // Text beside a layout block goes on a line of its own.
        let block = |glyph: &LayoutGlyph| {
            glyph.metadata & OBJECT != 0
                && matches!(
                    self.layout_objects.get(glyph.metadata & 0xff_ff_ff),
                    Some(LaidOutObject::Layout(..))
                )
        };
        self.editor
            .with_buffer(|buffer| caret_in_text(buffer, cursor, block))
    }

    fn caret_geometry(&self, scale_factor: f32) -> (f32, f32, f32) {
        self.caret_at(self.editor.cursor())
            .map_or((0.0, 0.0, LINE_HEIGHT_LOGICAL), |(x, y, height)| {
                (x / scale_factor, y / scale_factor, height / scale_factor)
            })
    }

    /// Where the letters of the caret's line begin and end, from left to right.
    pub fn line_ends(&self) -> Option<(f32, f32)> {
        let scale_factor = f32::from_bits(self.layout_key?.scale_bits);
        let cursor = self.editor.cursor();
        let (left, right) = self.editor.with_buffer(|buffer| {
            let (x, line) = paragraphs::caret_row(buffer, cursor)?;
            let letters = line.glyphs.iter().map(|glyph| (glyph.x, glyph.x + glyph.w));
            Some(letters.fold((x, x), |(left, right), (start, end)| {
                (left.min(start), right.max(end))
            }))
        })?;
        Some((left / scale_factor, right / scale_factor))
    }

    /// Where the caret would show for another cursor, relative to where it is.
    fn cursor_rect(&self, cursor: Cursor) -> Option<LogicalRect> {
        let scale_factor = f32::from_bits(self.layout_key?.scale_bits);
        let (caret_x, caret_y, _) = self.caret_geometry(scale_factor);
        let (x, y, height) = self.caret_at(cursor)?;
        Some(LogicalRect::new(
            LogicalPoint::new(x / scale_factor - caret_x, y / scale_factor - caret_y),
            LogicalSize::new(0.0, height / scale_factor),
        ))
    }

    /// The same for an offset in the text that shows, with what is being composed.
    fn cursor_rect_at(&self, offset: usize, affinity: Affinity) -> Option<LogicalRect> {
        let cursor = self.paragraphs.cursor(i32::try_from(offset).ok()?);
        self.cursor_rect(Cursor { affinity, ..cursor })
    }

    /// The cursor and the anchor of the selection as they show, relative to the caret.
    fn cursor_and_anchor(&self) -> Option<(LogicalRect, LogicalRect)> {
        let cursor = self.editor.cursor();
        let anchor = match self.editor.selection() {
            Selection::Normal(anchor) if place(anchor) != place(cursor) => anchor,
            _ => {
                let cursor = self.cursor_rect(cursor)?;
                return Some((cursor, cursor));
            }
        };
        // Each end shows beside the letter that is selected there. Where a line wraps, a
        // selection starts on the next line.
        let forward = place(anchor) < place(cursor);
        let end = |cursor, starts| {
            let affinity = Affinity::from_after(starts);
            self.cursor_rect(Cursor { affinity, ..cursor })
        };
        Some((end(cursor, !forward)?, end(anchor, forward)?))
    }

    /// The offset of the place in the text that shows which is closest to `position`, which is
    /// relative to the caret.
    fn offset_at(&self, position: LogicalPoint) -> Option<usize> {
        let scale_factor = f32::from_bits(self.layout_key?.scale_bits);
        let (caret_x, caret_y, _) = self.caret_geometry(scale_factor);
        let x = ((caret_x + position.x) * scale_factor).max(0.0);
        let y = ((caret_y + position.y) * scale_factor).max(0.0);
        let cursor = self.editor.with_buffer(|buffer| buffer.hit(x, y))?;
        Some(self.paragraphs.shown_offset(self.paragraphs.snap(cursor)))
    }

    #[cfg(test)]
    fn glyph_left(&self, offset: usize) -> f32 {
        self.editor.with_buffer(|buffer| {
            buffer
                .layout_runs()
                .flat_map(|run| run.glyphs.iter())
                .find(|glyph| glyph.start >= offset)
                .map_or(f32::MAX, |glyph| glyph.x)
        })
    }

    /// Paints those of the `wanted` tiles that are missing or show something else now, and
    /// returns how many that were.
    fn paint_tiles(
        &mut self,
        wanted: RangeInclusive<u32>,
        tile_height: u32,
        scale: f32,
        style: ComposeEditorStyle,
    ) -> usize {
        let width = self
            .layout_key
            .map_or(1, |layout| layout.physical_width.max(1));
        let content_height = self.content_height_physical.ceil().max(1.0) as u32;
        let (contents, drawn) = self.draw(&wanted, tile_height, scale, style);
        let mut painted = 0;
        for (index, mut content) in wanted.zip(contents) {
            let top = index.saturating_mul(tile_height);
            let height = tile_height.min(content_height.saturating_sub(top));
            // The last tile grows with the text, also by a line that is still empty.
            height.hash(&mut content);
            let content = content.finish();
            let shown = self.tiles.get(&index);
            if height == 0 || shown.is_some_and(|tile| tile.content == content) {
                continue;
            }
            let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
            let mut canvas = TileCanvas::new(width, height, top, pixels.make_mut_bytes());
            for (_, drawing) in drawn
                .iter()
                .filter(|(rows, _)| rows.start < (top + height) as i32 && rows.end > top as i32)
            {
                canvas.draw(drawing, &mut self.font_system, &mut self.glyphs);
            }
            self.tiles.insert(
                index,
                RenderedComposeTile {
                    image: Image::from_rgba8_premultiplied(pixels),
                    y: top as f32 / scale,
                    height: height as f32 / scale,
                    content,
                },
            );
            painted += 1;
        }
        painted
    }

    /// Everything that shows in the `wanted` tiles in the order it's drawn, each with the rows
    /// it reaches, and for each tile a hash of what shows there.
    fn draw(
        &mut self,
        wanted: &RangeInclusive<u32>,
        tile_height: u32,
        scale: f32,
        style: ComposeEditorStyle,
    ) -> (Vec<DefaultHasher>, Vec<(Range<i32>, Drawing)>) {
        let mut tiles = TileContents {
            font_system: &mut self.font_system,
            glyphs: &mut self.glyphs,
            first: *wanted.start(),
            tile_height,
            contents: vec![DefaultHasher::new(); wanted.clone().count()],
            drawn: Vec::new(),
        };
        // Images and highlights go behind the text and the selection.
        let mut images = Vec::new();
        self.editor.with_buffer(|buffer| {
            let rows = tiles.rows();
            for run in buffer.layout_runs() {
                if run.line_top > rows.end as f32 {
                    break;
                }
                if run.line_top + run.line_height < rows.start as f32 {
                    continue;
                }
                for glyph in run.glyphs.iter() {
                    if glyph.metadata & OBJECT != 0 {
                        images.push((
                            glyph.metadata & 0xff_ff_ff,
                            glyph.x,
                            glyph.w,
                            run.line_top + run.line_height,
                        ));
                        continue;
                    }
                    if glyph.metadata & HIGHLIGHTED == 0 {
                        continue;
                    }
                    let left = glyph.x.floor();
                    tiles.rectangle(
                        left as i32,
                        run.line_top.floor() as i32,
                        (glyph.x + glyph.w - left).ceil() as u32,
                        run.line_height.ceil() as u32,
                        cosmic_rgb((glyph.metadata & 0xff_ff_ff) as Rgb),
                    );
                }
            }
        });
        for (slot, x, width, bottom) in images {
            let image = match self.layout_objects.get(slot) {
                Some(LaidOutObject::Image(image)) => image,
                // A layout block fills its line, from the line's start.
                Some(LaidOutObject::Layout(id, align, picture)) => {
                    let y = (bottom - picture.height as f32).round() as i32;
                    tiles.add(
                        y..y.saturating_add(picture.height as i32),
                        Drawing::Picture {
                            x: x.round() as i32,
                            y,
                            width: picture.width,
                            height: picture.height,
                            id: PictureId::Layout(*id, *align),
                            painted: picture.painted,
                            pixels: Arc::clone(&picture.pixels),
                        },
                    );
                    continue;
                }
                None => continue,
            };
            // Bottom up on its line, as images sit on the text's line in a message.
            let width = width.round().max(1.0) as u32;
            let height = (width as f32 * image.height as f32 / image.width.max(1) as f32)
                .round()
                .max(1.0) as u32;
            let key = (image.id, width, height);
            let pixels = match self.image_pixels.get(&key) {
                Some(pixels) => pixels.clone(),
                None => {
                    // Only the size it shows at now is kept, as the window or the image
                    // changes size.
                    self.image_pixels.retain(|(id, _, _), _| *id != image.id);
                    let pixels = decode_image(image, width, height);
                    self.image_pixels.insert(key, pixels.clone());
                    pixels
                }
            };
            let y = (bottom - height as f32).round() as i32;
            tiles.add(
                y..y.saturating_add(height as i32),
                Drawing::Picture {
                    x: x.round() as i32,
                    y,
                    width,
                    height,
                    id: PictureId::Image(image.id),
                    painted: (width, height),
                    pixels,
                },
            );
        }
        self.editor.render(
            &mut tiles,
            cosmic_color(style.text),
            CosmicColor::rgba(0, 0, 0, 0),
            cosmic_color(style.selection),
            cosmic_color(style.selected_text),
        );
        for squiggle in &self.squiggles {
            tiles.add(
                squiggle.rows(scale),
                Drawing::Squiggle(*squiggle, scale, cosmic_color(style.misspelling)),
            );
        }
        (tiles.contents, tiles.drawn)
    }

    /// Where the image or layout block that starts the selection shows, in logical pixels, as
    /// the tiles paint it: on the bottom of its line.
    fn object_box(&self, selection: ComposeSelection, scale_factor: f32) -> Option<[f32; 4]> {
        if !self.paragraphs.preedit.is_empty() {
            return None;
        }
        let cursor = self.paragraphs.cursor(selection.start.min(selection.end));
        self.editor.with_buffer(|buffer| {
            buffer
                .layout_runs()
                .filter(|run| run.line_i == cursor.line)
                .find_map(|run| {
                    let glyph = run.glyphs.iter().find(|glyph| {
                        glyph.metadata & OBJECT != 0 && glyph.start == cursor.index
                    })?;
                    let (width, height) =
                        match self.layout_objects.get(glyph.metadata & 0xff_ff_ff)? {
                            LaidOutObject::Image(image) => {
                                let width = glyph.w.round().max(1.0);
                                let height = (width * image.height as f32
                                    / image.width.max(1) as f32)
                                    .round()
                                    .max(1.0);
                                (width, height)
                            }
                            LaidOutObject::Layout(_, _, picture) => {
                                (picture.width as f32, picture.height as f32)
                            }
                        };
                    let top = (run.line_top + run.line_height - height).round();
                    Some([
                        glyph.x.round() / scale_factor,
                        top / scale_factor,
                        width / scale_factor,
                        height / scale_factor,
                    ])
                })
        })
    }

    /// The image under a point of the layout, in physical pixels: its line, and its place in
    /// the line.
    fn image_at(&self, x: f32, y: f32) -> Option<(usize, Range<usize>)> {
        self.editor.with_buffer(|buffer| {
            buffer
                .layout_runs()
                .filter(|run| y >= run.line_top && y < run.line_top + run.line_height)
                .find_map(|run| {
                    run.glyphs
                        .iter()
                        .find(|glyph| {
                            glyph.metadata & OBJECT != 0 && x >= glyph.x && x < glyph.x + glyph.w
                        })
                        .map(|glyph| (run.line_i, glyph.start..glyph.end))
                })
        })
    }

    /// The height at which a finger holds the text. What is just below the text counts for its last
    /// line, as in Android's own text fields. Those end there, but a message has the rest of its
    /// page below. A hold farther down goes to the end of the text, as a tap does, to paste there.
    fn held_height(&self, y: f32) -> f32 {
        self.editor.with_buffer(|buffer| {
            let Some(last) = buffer.layout_runs().last() else {
                return y;
            };
            let bottom = last.line_top + last.line_height;
            if (bottom..bottom + buffer.metrics().line_height).contains(&y) {
                bottom - last.line_height / 2.0
            } else {
                y
            }
        })
    }

    /// Whether a place is on the text of a line, rather than beside or below it.
    fn is_on_text(&self, x: f32, y: f32) -> bool {
        self.editor.with_buffer(|buffer| {
            buffer
                .layout_runs()
                .find(|run| y < run.line_top + run.line_height)
                .is_some_and(|run| {
                    let ends = run.glyphs.iter().map(|glyph| (glyph.x, glyph.x + glyph.w));
                    ends.reduce(|(left, right), (start, end)| (left.min(start), right.max(end)))
                        .is_some_and(|(left, right)| (left..=right).contains(&x))
                })
        })
    }

    /// Whether a place is on the selection, rather than beside the text or below it.
    fn is_on_selection(&self, x: f32, y: f32) -> bool {
        let Some((start, end)) = self.editor.selection_bounds() else {
            return false;
        };
        let closest = self.editor.with_buffer(|buffer| {
            let cursor = self.paragraphs.snap(buffer.hit(x, y)?);
            let (caret_x, run) = paragraphs::caret_row(buffer, cursor)?;
            let (top, height) = (run.line_top, run.line_height);
            // A letter is hardly wider than its line is high.
            let is_near = (x - caret_x).abs() <= height && (top..top + height).contains(&y);
            is_near.then_some(place(cursor))
        });
        place(start) != place(end)
            && closest.is_some_and(|closest| (place(start)..=place(end)).contains(&closest))
    }

    /// Counts a press that follows another within a moment. A busy app gets to one only after it
    /// has `waited`.
    fn next_click_count(&mut self, x: f32, y: f32, touch: bool, waited: Duration) -> u8 {
        let (interval, distance) = if touch {
            (DOUBLE_TAP_INTERVAL, MULTI_TAP_DISTANCE)
        } else {
            (DOUBLE_CLICK_INTERVAL, MULTI_CLICK_DISTANCE)
        };
        let now = Instant::now();
        let made = now.checked_sub(waited).unwrap_or(now);
        let first = self.last_pointer_down.filter(|(previous, px, py)| {
            made.duration_since(*previous) <= interval
                && if touch {
                    (x - px).hypot(y - py) < distance
                } else {
                    (x - px).abs() <= distance && (y - py).abs() <= distance
                }
        });
        // Each tap may be so far from the first one, as in the app's other text fields.
        let place = first
            .filter(|_| touch)
            .map_or((x, y), |(_, px, py)| (px, py));
        self.last_pointer_down = Some((made, place.0, place.1));
        if first.is_some() {
            self.click_count.saturating_add(1).min(3)
        } else {
            1
        }
    }
}

/// Fonts for serif and monospace text in the editor, best first: those the message names for
/// its readers, then ones systems ship that look like them.
const SERIF_FONTS: [&str; 7] = [
    "Times New Roman",
    "Times",
    "Liberation Serif",
    "Tinos",
    "Noto Serif",
    "DejaVu Serif",
    "Georgia",
];
const MONOSPACE_FONTS: [&str; 9] = [
    "Courier New",
    "Courier",
    "Liberation Mono",
    "Cousine",
    "Menlo",
    "Consolas",
    "Noto Sans Mono",
    "DejaVu Sans Mono",
    "Droid Sans Mono",
];

/// Points the serif and monospace families at the first of their fonts installed. cosmic-text
/// picks fonts of some Linux systems, which Windows and macOS don't have, and a family without
/// its font falls back to another kind of type.
fn choose_generic_families(db: &mut cosmic_text::fontdb::Database) {
    let installed = |fonts: &[&'static str]| {
        fonts.iter().copied().find(|font| {
            db.faces().any(|face| {
                face.families
                    .iter()
                    .any(|(family, _)| family.eq_ignore_ascii_case(font))
            })
        })
    };
    let (serif, monospace) = (installed(&SERIF_FONTS), installed(&MONOSPACE_FONTS));
    if let Some(serif) = serif {
        db.set_serif_family(serif);
    }
    if let Some(monospace) = monospace {
        db.set_monospace_family(monospace);
    }
}

fn rich_spans<'a>(
    document: &'a RichComposeDocument,
    preedit_offset: usize,
    preedit_text: &'a str,
    default_attrs: &Attrs<'static>,
    look: TextLook,
    objects: &mut Vec<LaidOutObject>,
    picture: &mut dyn FnMut(&LayoutBlock, Alignment) -> Arc<LayoutPicture>,
) -> Vec<(&'a str, Attrs<'a>)> {
    let runs = document.style_runs();
    let mut spans = Vec::with_capacity(runs.len().saturating_add(2).max(1));
    let mut inserted_preedit = preedit_text.is_empty();
    let preedit_attrs = character_attrs(default_attrs, document.typing_style(), look)
        .underline(UnderlineStyle::Single);

    for run in runs {
        if let Some(embed) = &run.style.embed {
            // Each placeholder becomes the object's space. The IME composes between them.
            let slot = objects.len();
            let attrs = match embed {
                Embed::Image(image) => {
                    objects.push(LaidOutObject::Image(image.clone()));
                    image_attrs(default_attrs, image, look, slot)
                }
                Embed::Layout(block) => {
                    let align = run.style.paragraph.align;
                    let picture = picture(block.as_ref(), align);
                    let attrs = layout_attrs(default_attrs, &picture, look, slot);
                    objects.push(LaidOutObject::Layout(block.id, align, picture));
                    attrs
                }
            };
            for (offset, _) in document.text()[run.range.clone()].char_indices() {
                if !inserted_preedit && preedit_offset <= run.range.start + offset {
                    push_span(&mut spans, preedit_text, preedit_attrs.clone());
                    inserted_preedit = true;
                }
                push_span(&mut spans, OBJECT_SPACE, attrs.clone());
            }
            continue;
        }
        let attrs = character_attrs(default_attrs, &run.style, look);
        if !inserted_preedit && preedit_offset <= run.range.start {
            push_span(&mut spans, preedit_text, preedit_attrs.clone());
            inserted_preedit = true;
        }
        if !inserted_preedit && preedit_offset < run.range.end {
            push_span(
                &mut spans,
                &document.text()[run.range.start..preedit_offset],
                attrs.clone(),
            );
            push_span(&mut spans, preedit_text, preedit_attrs.clone());
            push_span(
                &mut spans,
                &document.text()[preedit_offset..run.range.end],
                attrs,
            );
            inserted_preedit = true;
        } else {
            push_span(&mut spans, &document.text()[run.range.clone()], attrs);
        }
    }
    if !inserted_preedit {
        push_span(&mut spans, preedit_text, preedit_attrs);
    }
    if spans.is_empty() {
        spans.push(("", default_attrs.clone()));
    }
    spans
}

fn push_span<'a>(spans: &mut Vec<(&'a str, Attrs<'a>)>, text: &'a str, attrs: Attrs<'a>) {
    if !text.is_empty() {
        spans.push((text, attrs));
    }
}

/// What styled text looks like in the editor: the theme's darkness, the size of normal text
/// and the color of links.
#[derive(Clone, Copy)]
struct TextLook {
    dark: bool,
    metrics: Metrics,
    link: CosmicColor,
    /// The width text lays out in, which images shrink to fit.
    width: f32,
    /// Every font is the fixed-width one.
    fixed_width: bool,
}

/// Marks a glyph's metadata as highlighted, with the highlight's color in its low bits.
const HIGHLIGHTED: usize = 1 << 24;
/// Marks a glyph's metadata as an object's space, with its slot in the layout's objects in its
/// low bits.
const OBJECT: usize = 1 << 25;

/// An image's size in the layout, in physical pixels: as shown in the message, and no wider
/// than the text.
fn image_layout_size(image: &InlineImage, look: TextLook) -> (f32, f32) {
    let scale = look.metrics.font_size / FONT_SIZE_LOGICAL;
    let (width, height) = image.shown_size();
    let width = width as f32 * scale;
    let height = height as f32 * scale;
    let fit = (look.width / width).min(1.0);
    (
        (width * fit).max(1.0).floor(),
        (height * fit).max(1.0).round(),
    )
}

/// The attributes of an image's space: transparent, as wide as the image by its letter
/// spacing, and with a line as tall as the image.
fn image_attrs(
    default_attrs: &Attrs<'static>,
    image: &InlineImage,
    look: TextLook,
    slot: usize,
) -> Attrs<'static> {
    let (width, height) = image_layout_size(image, look);
    default_attrs
        .clone()
        .color(CosmicColor::rgba(0, 0, 0, 0))
        .letter_spacing(width / look.metrics.font_size)
        .metrics(Metrics::new(look.metrics.font_size, height))
        .metadata(OBJECT | slot)
}

/// The attributes of a layout block's space: transparent, as wide as the text, as the block
/// goes out on lines of its own whatever is written beside it, and with a line as tall as its
/// picture.
fn layout_attrs(
    default_attrs: &Attrs<'static>,
    picture: &LayoutPicture,
    look: TextLook,
    slot: usize,
) -> Attrs<'static> {
    let width = look.width.floor().max(1.0);
    default_attrs
        .clone()
        .color(CosmicColor::rgba(0, 0, 0, 0))
        .letter_spacing(width / look.metrics.font_size)
        .metrics(Metrics::new(
            look.metrics.font_size,
            (picture.height as f32).max(1.0),
        ))
        .metadata(OBJECT | slot)
}

/// The memory `pictures` take.
fn picture_bytes(pictures: &LayoutPictures) -> usize {
    pictures.values().map(|picture| picture.pixels.len()).sum()
}

/// `block` painted `width` logical pixels wide at `scale`, lined up as `align` says, in
/// `colors`, from no more than `room` bytes. One that can't be painted shows as a gray box, as
/// an image that can't be decoded does.
fn layout_picture(
    block: &LayoutBlock,
    align: Alignment,
    width: f32,
    scale: f32,
    colors: EmailAppearance,
    room: usize,
) -> Arc<LayoutPicture> {
    let align = match align {
        Alignment::Auto => "left",
        physical => physical.name(),
    };
    let html = crate::compose_paste::with_picture_boxes(&block.html);
    let painted = crate::renderer::paint_layout_block(&html, align, width, scale, colors, room);
    Arc::new(painted.unwrap_or_else(|error| {
        tracing::warn!(%error, "layout block shown as a box");
        let width = (width * scale).ceil().max(1.0) as u32;
        let height = (LINE_HEIGHT_LOGICAL * 2.0 * scale).ceil() as u32;
        LayoutPicture {
            width,
            height,
            painted: (width, height),
            pixels: [0x60, 0x60, 0x60, 0x60]
                .repeat(width as usize * height as usize)
                .into(),
        }
    }))
}

fn character_attrs<'a>(
    default_attrs: &Attrs<'static>,
    style: &'a CharacterStyle,
    look: TextLook,
) -> Attrs<'a> {
    let mut attrs = default_attrs.clone();
    attrs.isolate = style.inline_direction.map(paragraphs::text_direction);
    if style.marks & BOLD != 0 {
        attrs = attrs.weight(Weight::BOLD);
    }
    if style.marks & ITALIC != 0 {
        attrs = attrs.style(Style::Italic);
    }
    if style.marks & UNDERLINE != 0 {
        attrs = attrs.underline(UnderlineStyle::Single);
    }
    if style.marks & STRIKE != 0 {
        attrs = attrs.strikethrough();
    }
    match &style.family {
        FontFamily::Default => {}
        FontFamily::Serif => attrs = attrs.family(Family::Serif),
        FontFamily::Monospace => attrs = attrs.family(Family::Monospace),
        FontFamily::Named(name) => attrs = attrs.family(Family::Name(name)),
    }
    if style.marks & CODE != 0 || look.fixed_width {
        attrs = attrs.family(Family::Monospace);
    }
    // A heading shows bold at its own size, whatever size its text has, as it goes out.
    let scale = if style.heading > 0 {
        attrs = attrs.weight(Weight::BOLD);
        crate::rich_compose::heading_scale(style.heading)
    } else {
        style.size.scale()
    };
    if scale != 1.0 {
        attrs = attrs.metrics(Metrics::new(
            look.metrics.font_size * scale,
            look.metrics.line_height * scale,
        ));
    }
    if style.link.is_some() {
        attrs = attrs.color(look.link);
    }
    match (style.highlight, style.color) {
        // Text on a highlight keeps to the highlight's contrast in either theme.
        (Some(highlight), color) => {
            attrs = attrs
                .metadata(HIGHLIGHTED | highlight as usize)
                .color(cosmic_rgb(color.unwrap_or(text_on(highlight))));
        }
        (None, Some(color)) => attrs = attrs.color(cosmic_rgb(shown_color(color, look.dark))),
        (None, None) => {}
    }
    attrs
}

fn cosmic_rgb(color: Rgb) -> CosmicColor {
    CosmicColor::rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}

/// Relative luminance, as WCAG defines it.
fn rgb_luminance(color: Rgb) -> f32 {
    let channel = |shift: u32| {
        let value = ((color >> shift) & 0xff) as f32 / 255.0;
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

fn luminance(color: Color) -> f32 {
    rgb_luminance(
        (u32::from(color.red()) << 16) | (u32::from(color.green()) << 8) | u32::from(color.blue()),
    )
}

/// Near-black or white, whichever reads on `highlight`.
fn text_on(highlight: Rgb) -> Rgb {
    if rgb_luminance(highlight) > 0.18 {
        0x20_21_24
    } else {
        0xff_ff_ff
    }
}

/// A text color as the editor shows it: as chosen, or lightened toward white on a dark theme
/// when it would be too dark to read there. The message keeps the chosen color.
fn shown_color(color: Rgb, dark: bool) -> Rgb {
    if !dark || rgb_luminance(color) >= 0.18 {
        return color;
    }
    let lighten = |shift: u32| {
        let value = (color >> shift) & 0xff;
        (value + (0xff - value) / 2) << shift
    };
    lighten(16) | lighten(8) | lighten(0)
}

/// Whether a key is Backspace or Delete, true for Backspace. Leave word and
/// line shortcuts and Shift+Delete (cut) to the platform input.
pub(crate) fn delete_key(
    key: &str,
    control: bool,
    shift: bool,
    alt: bool,
    meta: bool,
) -> Option<bool> {
    use slint::platform::Key;
    if control || alt || meta || key.len() != 1 {
        return None;
    }
    match key.chars().next()? {
        key if key == char::from(Key::Backspace) => Some(true),
        key if key == char::from(Key::Delete) && !shift => Some(false),
        _ => None,
    }
}

fn navigation_motion(key: &str, control: bool, alt: bool, meta: bool) -> Option<Motion> {
    let key = key.chars().next()?;
    let word = control || alt;
    match key {
        '\u{f700}' if meta => Some(Motion::BufferStart),
        '\u{f701}' if meta => Some(Motion::BufferEnd),
        '\u{f700}' if control => Some(Motion::ParagraphStart),
        '\u{f701}' if control => Some(Motion::ParagraphEnd),
        '\u{f700}' => Some(Motion::Up),
        '\u{f701}' => Some(Motion::Down),
        '\u{f702}' if meta => Some(Motion::Home),
        '\u{f703}' if meta => Some(Motion::End),
        '\u{f702}' if word => Some(Motion::LeftWord),
        '\u{f703}' if word => Some(Motion::RightWord),
        '\u{f702}' => Some(Motion::Left),
        '\u{f703}' => Some(Motion::Right),
        '\u{f729}' if control || meta => Some(Motion::BufferStart),
        '\u{f72b}' if control || meta => Some(Motion::BufferEnd),
        '\u{f729}' => Some(Motion::Home),
        '\u{f72b}' => Some(Motion::End),
        '\u{f72c}' => Some(Motion::PageUp),
        '\u{f72d}' => Some(Motion::PageDown),
        _ => None,
    }
}

/// How far a press selects at once, and a drag after it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SelectBy {
    Characters,
    Words,
    Paragraphs,
}

/// What a press selected at once, such as the word of a double click.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PressedSelection {
    by: SelectBy,
    start: Cursor,
    end: Cursor,
}

impl PressedSelection {
    /// `range` of the paragraph `line`. Each end shows beside the letter that is selected there.
    fn of(by: SelectBy, line: usize, range: Range<usize>) -> Self {
        Self {
            by,
            start: Cursor::new_with_affinity(line, range.start, Affinity::After),
            end: Cursor::new_with_affinity(line, range.end, Affinity::Before),
        }
    }

    /// The anchor and the cursor of a drag that has come to `span`. Whichever way it goes, what
    /// was pressed stays selected, as in the system's own text fields.
    fn dragged_to(self, span: Self) -> (Cursor, Cursor) {
        if place(span.start) < place(self.start) {
            (self.end, span.start)
        } else if place(span.end) > place(self.end) {
            (self.start, span.end)
        } else {
            (self.start, self.end)
        }
    }
}

/// Where a cursor is in the text, on whichever side of a border it shows.
fn place(cursor: Cursor) -> (usize, usize) {
    (cursor.line, cursor.index)
}

/// What a double click takes at `offset`: the word, the spaces or the mark that was pressed, by the
/// word boundaries of Unicode (UAX #29). Where two of them meet, `affinity` tells which one it was.
/// A finger isn't as exact as a mouse, so with `touch` a word that `offset` is at an end of comes
/// before the spaces or the mark beside it. Where a line `wraps`, what is on the other side is in
/// the next line or in the one before, so the word is on the far side of the spaces or the mark.
fn word_at(
    paragraph: &str,
    offset: usize,
    affinity: Affinity,
    touch: bool,
    wraps: bool,
) -> Range<usize> {
    let segments = || {
        paragraph
            .split_word_bound_indices()
            .map(|(start, segment)| start..start + segment.len())
    };
    let before = |place| segments().find(|segment| segment.start < place && place <= segment.end);
    let after = |place| segments().find(|segment| segment.contains(&place));
    let (pressed, beside) = match (affinity.after(), wraps) {
        (true, false) => (after(offset), before(offset)),
        (false, false) => (before(offset), after(offset)),
        (true, true) => {
            let pressed = after(offset);
            let beside = pressed.as_ref().and_then(|pressed| after(pressed.end));
            (pressed, beside)
        }
        (false, true) => {
            let pressed = before(offset);
            let beside = pressed.as_ref().and_then(|pressed| before(pressed.start));
            (pressed, beside)
        }
    };
    let Some(pressed) = pressed.or_else(|| beside.clone()) else {
        return offset..offset;
    };
    let is_word =
        |segment: &Range<usize>| paragraph[segment.clone()].contains(char::is_alphanumeric);
    // A narrow no-break space can be part of a word, as in "10 000".
    if is_word(&pressed) {
        return pressed;
    }
    if touch && let Some(word) = beside.filter(is_word) {
        return word;
    }
    if !paragraph[pressed.clone()].contains(char::is_whitespace) {
        return pressed;
    }
    // Unicode parts a tab or a no-break space from the spaces beside it.
    let start = paragraph[..pressed.start].trim_end().len();
    let end = paragraph.len() - paragraph[pressed.end..].trim_start().len();
    start..end
}

fn cosmic_color(color: Color) -> CosmicColor {
    CosmicColor::rgba(color.red(), color.green(), color.blue(), color.alpha())
}

impl Squiggle {
    /// The middle of its wave, two pixels of `scale` below the baseline.
    fn middle(&self, scale: f32) -> f32 {
        self.baseline + 3.0 * scale
    }

    /// The rows it's drawn in.
    fn rows(&self, scale: f32) -> Range<i32> {
        let reach = scale + 0.5 * scale.max(1.0) + 1.0;
        let middle = self.middle(scale);
        (middle - reach).floor() as i32..(middle + reach).ceil() as i32 + 1
    }
}

/// The caret as it shows: with the height and place of the text it stands in. A picture or
/// bigger letters can make the line much higher than that.
/// What's typed follows the text before the caret, and otherwise the text after it.
///
/// `block` tells which glyphs are objects without text beside them. The caret there is as high
/// as the line.
fn caret_in_text(
    buffer: &Buffer,
    cursor: Cursor,
    block: impl Fn(&LayoutGlyph) -> bool,
) -> Option<(f32, f32, f32)> {
    let (x, run) = paragraphs::caret_row(buffer, cursor)?;
    let line = (x, run.line_top, run.line_height);
    if run.glyphs.iter().any(block) {
        return Some(line);
    }
    let text = || run.glyphs.iter().filter(|g| g.metadata & OBJECT == 0);
    let beside = text()
        .filter(|g| g.end <= cursor.index)
        .max_by_key(|g| g.end)
        .or_else(|| text().min_by_key(|g| g.start));
    // Beside nothing but pictures, text has the size their spaces have.
    let Some(glyph) = beside.or_else(|| run.glyphs.first()) else {
        return Some(line);
    };
    let height = beside
        .and_then(|g| g.line_height_opt)
        .unwrap_or(buffer.metrics().line_height);
    if height >= run.line_height {
        return Some(line);
    }
    let Some((ascent, descent)) = buffer.lines[run.line_i].shape_opt().and_then(|shape| {
        shape
            .spans
            .iter()
            .flat_map(|span| &span.words)
            .flat_map(|word| &word.glyphs)
            .find(|g| g.start == glyph.start && g.font_id == glyph.font_id)
            .map(|g| (g.ascent * glyph.font_size, g.descent * glyph.font_size))
    }) else {
        return Some(line);
    };
    // All text of a line is on one baseline, with half of what its height has to spare above
    // the letters and half below, as in a line of its own.
    let top = run.line_y - ascent - (height - ascent - descent) / 2.0;
    Some((x, top, height))
}

/// The caret's byte offset, unless text is selected.
fn collapsed_caret(selection: ComposeSelection) -> Option<usize> {
    (selection.start == selection.end)
        .then(|| usize::try_from(selection.end).ok())
        .flatten()
}

/// Where a word found in the document at `revision` is now, if it is still that whole word.
fn follow_word(
    document: &RichComposeDocument,
    revision: u64,
    range: Range<usize>,
) -> Option<Range<usize>> {
    match document.follow(revision, range) {
        Followed::Kept(range) | Followed::Bordered(range)
            if is_whole_word(document.text(), &range) =>
        {
            Some(range)
        }
        _ => None,
    }
}

/// Whether `range` of `text` is one whole word, as spell checking splits text into words. An
/// edit nearby can join a word to its neighbour, as typing a letter after "teh." does.
fn is_whole_word(text: &str, range: &Range<usize>) -> bool {
    if range.start >= range.end
        || range.end > text.len()
        || !text.is_char_boundary(range.start)
        || !text.is_char_boundary(range.end)
    {
        return false;
    }
    // Word breaks depend on a few characters around them, so a window splits the same.
    let mut from = range.start.saturating_sub(32);
    while !text.is_char_boundary(from) {
        from -= 1;
    }
    let mut to = (range.end + 32).min(text.len());
    while !text.is_char_boundary(to) {
        to += 1;
    }
    text[from..to]
        .unicode_word_indices()
        .any(|(start, word)| from + start == range.start && word.len() == range.len())
}

/// A wave of `scale` pixels' amplitude and line width, two below the baseline, antialiased
/// along its normal so steep parts don't thin out.
fn draw_squiggle(canvas: &mut TileCanvas<'_>, squiggle: &Squiggle, scale: f32, color: CosmicColor) {
    let amplitude = scale;
    let wavelength = 4.0 * scale;
    let half_width = 0.5 * scale.max(1.0);
    let middle = squiggle.middle(scale);
    let tau = std::f32::consts::TAU;
    for x in squiggle.left.floor() as i32..squiggle.right.ceil() as i32 {
        let phase = (x as f32 + 0.5 - squiggle.left) / wavelength * tau;
        let centre = middle - amplitude * phase.sin();
        let slope = amplitude * tau / wavelength * phase.cos();
        let reach = half_width * (1.0 + slope * slope).sqrt();
        for y in (centre - reach - 1.0).floor() as i32..=(centre + reach + 1.0).ceil() as i32 {
            let coverage = (reach + 0.5 - (y as f32 + 0.5 - centre).abs()).clamp(0.0, 1.0);
            if coverage > 0.0 {
                let alpha = (f32::from(color.a()) * coverage).round() as u8;
                canvas.blend(
                    x,
                    y,
                    CosmicColor::rgba(color.r(), color.g(), color.b(), alpha),
                );
            }
        }
    }
}

struct TileCanvas<'a> {
    width: u32,
    height: u32,
    y_offset: u32,
    pixels: &'a mut [u8],
}

impl<'a> TileCanvas<'a> {
    fn new(width: u32, height: u32, y_offset: u32, pixels: &'a mut [u8]) -> Self {
        Self {
            width,
            height,
            y_offset,
            pixels,
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: CosmicColor) {
        if x < 0 || y < self.y_offset as i32 {
            return;
        }
        let x = x as u32;
        let y = y as u32 - self.y_offset;
        if x >= self.width || y >= self.height || color.a() == 0 {
            return;
        }
        let index = ((y as usize * self.width as usize) + x as usize) * 4;
        blend_premultiplied(&mut self.pixels[index..index + 4], color);
    }

    /// Draws `pixels`, premultiplied RGBA `width` by `height`, with its top left at `x`, `y`.
    fn image(&mut self, x: i32, y: i32, width: u32, height: u32, pixels: &[u8]) {
        let top = self.y_offset as i32;
        let rows = (y.max(top)
            ..y.saturating_add(height as i32)
                .min(top + self.height as i32))
            .map(|row| row - y);
        for row in rows {
            for column in x.max(0)..x.saturating_add(width as i32).min(self.width as i32) {
                let source = ((row as usize * width as usize) + (column - x) as usize) * 4;
                let Some(source) = pixels.get(source..source + 4) else {
                    continue;
                };
                let index = (((y + row) as u32 - self.y_offset) as usize * self.width as usize
                    + column as usize)
                    * 4;
                let destination = &mut self.pixels[index..index + 4];
                let inverse = 255 - u32::from(source[3]);
                for (destination, source) in destination.iter_mut().zip(source) {
                    *destination = (u32::from(*source) + u32::from(*destination) * inverse / 255)
                        .min(255) as u8;
                }
            }
        }
    }

    /// Draws `pixels`, `from` wide and high, at the size `to`, each blended from the four
    /// nearest: a layout block too long to be painted at its full size.
    fn stretched_image(&mut self, x: i32, y: i32, to: (u32, u32), from: (u32, u32), pixels: &[u8]) {
        if pixels.len() < from.0 as usize * from.1 as usize * 4 {
            return;
        }
        // Where the middle of a pixel shown comes from: the pixel before it, the one after
        // it, and how much of 256 the second has.
        let source = |shown: u32, to: u32, from: u32| {
            let at = ((f64::from(shown) + 0.5) * f64::from(from) / f64::from(to.max(1)) - 0.5)
                .clamp(0.0, f64::from(from.saturating_sub(1)));
            let first = at as u32;
            let part = ((at - f64::from(first)) * 256.0) as u32;
            (
                first as usize,
                (first + 1).min(from.saturating_sub(1)) as usize,
                part,
            )
        };
        let columns = (0..to.0)
            .map(|column| source(column, to.0, from.0))
            .collect::<Vec<_>>();
        let top = self.y_offset as i32;
        let shown = y.max(top)..y.saturating_add(to.1 as i32).min(top + self.height as i32);
        let mut line = vec![0; to.0 as usize * 4];
        for row in shown {
            let (above, below, down) = source((row - y) as u32, to.1, from.1);
            for (pixel, &(left, right, across)) in
                line.as_chunks_mut::<4>().0.iter_mut().zip(&columns)
            {
                let at =
                    |row: usize, column: usize| &pixels[(row * from.0 as usize + column) * 4..];
                let corners = [
                    at(above, left),
                    at(above, right),
                    at(below, left),
                    at(below, right),
                ];
                for (channel, value) in pixel.iter_mut().enumerate() {
                    let [one, two, three, four] = corners.map(|corner| u32::from(corner[channel]));
                    let upper = one * (256 - across) + two * across;
                    let lower = three * (256 - across) + four * across;
                    *value = ((upper * (256 - down) + lower * down + (1 << 15)) >> 16) as u8;
                }
            }
            self.image(x, row, to.0, 1, &line);
        }
    }

    fn draw(&mut self, drawing: &Drawing, font_system: &mut FontSystem, glyphs: &mut GlyphImages) {
        match drawing {
            Drawing::Rectangle {
                x,
                y,
                width,
                height,
                color,
            } => self.rectangle(*x, *y, *width, *height, *color),
            Drawing::Glyph { x, y, key, color } => {
                if let Some(image) = glyphs.get(font_system, *key, *color) {
                    self.glyph(*x, *y, image, *color);
                }
            }
            Drawing::Picture {
                x,
                y,
                width,
                height,
                id: _,
                painted,
                pixels,
            } if *painted == (*width, *height) => self.image(*x, *y, *width, *height, pixels),
            Drawing::Picture {
                x,
                y,
                width,
                height,
                id: _,
                painted,
                pixels,
            } => self.stretched_image(*x, *y, (*width, *height), *painted, pixels),
            Drawing::Squiggle(squiggle, scale, color) => {
                draw_squiggle(self, squiggle, *scale, *color);
            }
        }
    }

    fn glyph(&mut self, x: i32, y: i32, image: &SwashImage, color: CosmicColor) {
        let left = x + image.placement.left;
        let top = y - image.placement.top;
        let width = image.placement.width as usize;
        let height = image.placement.height as usize;
        match image.content {
            SwashContent::Mask => {
                for row in 0..height {
                    for column in 0..width {
                        let mask = image.data[row * width + column];
                        let alpha = multiply_alpha(mask, color.a());
                        self.blend(
                            left + column as i32,
                            top + row as i32,
                            CosmicColor::rgba(color.r(), color.g(), color.b(), alpha),
                        );
                    }
                }
            }
            SwashContent::Color => {
                for row in 0..height {
                    for column in 0..width {
                        let index = (row * width + column) * 4;
                        self.blend(
                            left + column as i32,
                            top + row as i32,
                            CosmicColor::rgba(
                                image.data[index],
                                image.data[index + 1],
                                image.data[index + 2],
                                image.data[index + 3],
                            ),
                        );
                    }
                }
            }
            SwashContent::SubpixelMask => {
                for row in 0..height {
                    for column in 0..width {
                        // Swash stores subpixel masks as 32-bit RGBA. Use the
                        // strongest RGB coverage as grayscale antialiasing;
                        // the alpha byte is padding for this content type.
                        let index = (row * width + column) * 4;
                        let mask = image.data[index]
                            .max(image.data[index + 1])
                            .max(image.data[index + 2]);
                        let alpha = multiply_alpha(mask, color.a());
                        self.blend(
                            left + column as i32,
                            top + row as i32,
                            CosmicColor::rgba(color.r(), color.g(), color.b(), alpha),
                        );
                    }
                }
            }
        }
    }

    fn rectangle(&mut self, x: i32, y: i32, width: u32, height: u32, color: CosmicColor) {
        if width == 0 || height == 0 || color.a() == 0 {
            return;
        }
        let left = x.max(0) as u32;
        let right = x.saturating_add(width as i32).max(0) as u32;
        let top = y.max(self.y_offset as i32) as u32;
        let bottom = y
            .saturating_add(height as i32)
            .min(self.y_offset.saturating_add(self.height) as i32)
            .max(0) as u32;
        for py in top..bottom {
            for px in left..right.min(self.width) {
                self.blend(px as i32, py as i32, color);
            }
        }
    }
}

/// Something the text's surface shows, in physical pixels from its top left.
enum Drawing {
    /// A highlight, the selection, or a line under or through text.
    Rectangle {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: CosmicColor,
    },
    Glyph {
        x: i32,
        y: i32,
        key: CacheKey,
        color: CosmicColor,
    },
    Picture {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        id: PictureId,
        /// The width and height its pixels are in.
        painted: (u32, u32),
        pixels: Arc<[u8]>,
    },
    /// The line under a misspelled word, at this scale.
    Squiggle(Squiggle, f32, CosmicColor),
}

/// Tells pictures of the same size apart without looking at their pixels.
#[derive(Clone, Copy, Hash)]
enum PictureId {
    Image(u64),
    Layout(u64, Alignment),
}

impl Hash for Drawing {
    /// Everything its pixels follow from.
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Rectangle {
                x,
                y,
                width,
                height,
                color,
            } => (x, y, width, height, color).hash(state),
            Self::Glyph { x, y, key, color } => (x, y, key, color).hash(state),
            Self::Picture {
                x,
                y,
                width,
                height,
                id,
                painted: _,
                pixels: _,
            } => (x, y, width, height, id).hash(state),
            Self::Squiggle(squiggle, scale, color) => {
                [squiggle.left, squiggle.right, squiggle.baseline, *scale]
                    .map(f32::to_bits)
                    .hash(state);
                color.hash(state);
            }
        }
    }
}

/// Takes down what shows in some tiles, from the tile `first` on.
struct TileContents<'a> {
    font_system: &'a mut FontSystem,
    glyphs: &'a mut GlyphImages,
    first: u32,
    tile_height: u32,
    /// For each tile a hash of what shows there.
    contents: Vec<DefaultHasher>,
    /// Everything that shows in the tiles, in the order it's drawn, with the rows it reaches.
    drawn: Vec<(Range<i32>, Drawing)>,
}

impl TileContents<'_> {
    /// The rows the tiles cover.
    fn rows(&self) -> Range<i32> {
        let top = self.first.saturating_mul(self.tile_height);
        let height = (self.contents.len() as u32).saturating_mul(self.tile_height);
        top as i32..top.saturating_add(height) as i32
    }

    fn add(&mut self, rows: Range<i32>, drawing: Drawing) {
        let all = self.rows();
        let shown = rows.start.max(all.start)..rows.end.min(all.end);
        if shown.is_empty() {
            return;
        }
        let tile = |row: i32| (row - all.start) as usize / self.tile_height as usize;
        for content in &mut self.contents[tile(shown.start)..=tile(shown.end - 1)] {
            drawing.hash(content);
        }
        self.drawn.push((rows, drawing));
    }
}

impl Renderer for TileContents<'_> {
    fn rectangle(&mut self, x: i32, y: i32, width: u32, height: u32, color: CosmicColor) {
        // cosmic-text draws a caret of its own, here in a transparent color.
        if width == 0 || color.a() == 0 {
            return;
        }
        self.add(
            y..y.saturating_add(height as i32),
            Drawing::Rectangle {
                x,
                y,
                width,
                height,
                color,
            },
        );
    }

    fn glyph(&mut self, glyph: PhysicalGlyph, color: CosmicColor) {
        // Far from the tiles, not even a glyph's size is looked up.
        let rows = self.rows();
        if glyph.y < rows.start.saturating_sub(256) || glyph.y > rows.end.saturating_add(256) {
            return;
        }
        let Some(image) = self.glyphs.get(self.font_system, glyph.cache_key, color) else {
            return;
        };
        let top = glyph.y - image.placement.top;
        let bottom = top + image.placement.height as i32;
        self.add(
            top..bottom,
            Drawing::Glyph {
                x: glyph.x,
                y: glyph.y,
                key: glyph.cache_key,
                color,
            },
        );
    }
}

fn multiply_alpha(first: u8, second: u8) -> u8 {
    ((u16::from(first) * u16::from(second) + 127) / 255) as u8
}

/// An image's pixels at `width` by `height`, turned upright as its camera recorded, as
/// premultiplied RGBA. One it can't decode shows as a gray box.
fn decode_image(image: &InlineImage, width: u32, height: u32) -> Arc<[u8]> {
    if image.on_the_web.is_some() {
        return picture_box(image, width, height);
    }
    let decoded = (|| {
        // A photo is read at little more than the size it shows, rather than all of it.
        let read = if image.mime_type == "image/jpeg" {
            crate::photo_shrink::read_jpeg(&image.data, width, height)
        } else {
            None
        };
        let picture = match read {
            Some(picture) => picture,
            None => {
                let mut decoder = image::ImageReader::new(std::io::Cursor::new(&*image.data))
                    .with_guessed_format()
                    .ok()?
                    .into_decoder()
                    .ok()?;
                let orientation = image::ImageDecoder::orientation(&mut decoder).ok();
                let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
                if let Some(orientation) = orientation {
                    picture.apply_orientation(orientation);
                }
                picture
            }
        };
        Some(
            picture
                .resize_exact(width, height, image::imageops::FilterType::Triangle)
                .into_rgba8()
                .into_raw(),
        )
    })();
    let mut pixels = decoded
        .unwrap_or_else(|| [0xc8, 0xc8, 0xc8, 0xff].repeat(width as usize * height as usize));
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    pixels.into()
}

/// The box that stands for a picture on the web, which says what the picture shows.
fn picture_box(image: &InlineImage, width: u32, height: u32) -> Arc<[u8]> {
    let mut pixels = [0xc8, 0xc8, 0xc8, 0xff].repeat(width as usize * height as usize);
    if !image.alt.trim().is_empty() {
        let (shown_width, shown_height) = image.shown_size();
        // Narrower than it would show, the text keeps its size for the box that is left.
        let scale = (width as f32 / shown_width.max(1) as f32).clamp(1.0, 4.0);
        let html =
            crate::compose_paste::picture_box(shown_width, shown_height, &image.alt, "block");
        let painted = crate::renderer::paint_layout_block(
            &html,
            "left",
            width as f32 / scale,
            scale,
            EmailAppearance::default(),
            usize::MAX,
        );
        if let Ok(painted) = painted {
            let row = width.min(painted.width) as usize * 4;
            for (to, from) in pixels
                .chunks_exact_mut(width as usize * 4)
                .zip(painted.pixels.chunks_exact(painted.width as usize * 4))
            {
                for (to, from) in to[..row]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(from.as_chunks::<4>().0)
                {
                    if from[3] == 0xff {
                        *to = *from;
                    }
                }
            }
        }
    }
    pixels.into()
}

fn blend_premultiplied(destination: &mut [u8], source: CosmicColor) {
    let alpha = u32::from(source.a());
    let inverse = 255 - alpha;
    let premultiply = |channel: u8| (u32::from(channel) * alpha + 127) / 255;
    destination[0] =
        (premultiply(source.r()) + u32::from(destination[0]) * inverse / 255).min(255) as u8;
    destination[1] =
        (premultiply(source.g()) + u32::from(destination[1]) * inverse / 255).min(255) as u8;
    destination[2] =
        (premultiply(source.b()) + u32::from(destination[2]) * inverse / 255).min(255) as u8;
    destination[3] = (alpha + u32::from(destination[3]) * inverse / 255).min(255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_offsets_round_trip_across_unicode_lines() {
        let text = "héllo\n世界";
        let mut paragraphs = Paragraphs::default();
        let base = Attrs::new();
        let span = (text, base.clone());
        paragraphs.lines(&[span], &base, 0..0, |_| Default::default(), |_| false);
        for offset in [0, 1, 3, 6, 7, text.len() as i32] {
            let cursor = paragraphs.cursor(offset);
            assert_eq!(
                paragraphs.document_offset(cursor),
                valid_offset(text, offset) as i32
            );
        }
    }

    #[test]
    fn text_pasted_with_crlf_shows_and_takes_clicks_as_typed_text() {
        // Windows puts text on the clipboard with CRLF line ends, and in text that isn't plain
        // ASCII, cosmic-text starts a paragraph at the CR as at the LF.
        let pasted = "Café\r\nnext";
        let mut document = RichComposeDocument::default();
        let end = pasted.len() as i32;
        document.synchronize_key_edit(pasted, end, end, "");
        let mut typed = RichComposeDocument::default();
        typed.load("Café\nnext", 10, 10);
        let render = |editor: &mut CosmicComposeEditor, document: &RichComposeDocument| {
            editor.render(
                document,
                document.selection(),
                320.0,
                200.0,
                0.0,
                1.0,
                spelling_style(),
                "",
            )
        };
        let mut editor = CosmicComposeEditor::default();
        let shown = render(&mut editor, &document);
        let expected = render(&mut CosmicComposeEditor::default(), &typed);
        assert_eq!(shown.content_height, LINE_HEIGHT_LOGICAL * 2.0);
        assert_eq!(
            (shown.content_height, shown.caret_x, shown.caret_y),
            (expected.content_height, expected.caret_x, expected.caret_y)
        );
        assert!(shown.caret_x > 0.0);

        // A click on the first letter of the second line puts the caret before it.
        let (x, y) = editor.editor.with_buffer(|buffer| {
            buffer
                .layout_runs()
                .find_map(|run| {
                    let start = run.text.find("next")?;
                    let glyph = run.glyphs.iter().find(|glyph| glyph.start == start)?;
                    Some((glyph.x + 0.5, run.line_top + run.line_height / 2.0))
                })
                .expect("the second line in the layout")
        });
        let selection = editor
            .handle_pointer(
                &document,
                document.selection(),
                320.0,
                1.0,
                spelling_style(),
                "",
                x,
                y,
                "down",
                false,
                false,
                Duration::ZERO,
            )
            .unwrap();
        let next = document.text().find("next").unwrap() as i32;
        assert_eq!(
            selection,
            ComposeSelection {
                start: next,
                end: next
            }
        );
    }

    /// A message shown in the editor, to press and drag in.
    struct PressedText {
        editor: CosmicComposeEditor,
        document: RichComposeDocument,
        /// A finger presses it, not a mouse.
        touch: bool,
    }

    impl PressedText {
        fn new(document: RichComposeDocument) -> Self {
            let mut editor = CosmicComposeEditor::default();
            painted(&mut editor, &document, 320.0, 1.0, spelling_style());
            Self {
                editor,
                document,
                touch: false,
            }
        }

        fn with(text: &str) -> Self {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            Self::new(document)
        }

        fn line_height(&self) -> f32 {
            let editor = &self.editor.editor;
            editor.with_buffer(|buffer| buffer.metrics().line_height)
        }

        /// The place at `along` of the width of the letter at `offset`.
        fn place(&self, offset: usize, along: f32) -> (f32, f32) {
            let place = self.editor.paragraphs.cursor(offset as i32);
            self.editor.editor.with_buffer(|buffer| {
                buffer
                    .layout_runs()
                    .filter(|run| run.line_i == place.line)
                    .find_map(|run| {
                        let glyph = run.glyphs.iter().find(|glyph| glyph.start == place.index)?;
                        let y = run.line_top + run.line_height / 2.0;
                        Some((glyph.x + glyph.w * along, y))
                    })
                    .expect("the letter in the layout")
            })
        }

        /// Sends `kind` there. Returns the anchor and the cursor of the selection it makes.
        fn point(&mut self, kind: &str, offset: usize, along: f32) -> (i32, i32) {
            let (x, y) = self.place(offset, along);
            self.point_at(kind, x, y)
        }

        fn point_at(&mut self, kind: &str, x: f32, y: f32) -> (i32, i32) {
            // The clicks follow each other at once, however busy the machine is.
            if let Some((last, ..)) = &mut self.editor.last_pointer_down {
                *last = Instant::now();
            }
            let selection = self
                .editor
                .handle_pointer(
                    &self.document,
                    self.document.selection(),
                    320.0,
                    1.0,
                    spelling_style(),
                    "",
                    x,
                    y,
                    kind,
                    false,
                    self.touch,
                    Duration::ZERO,
                )
                .unwrap_or_else(|| self.document.selection());
            self.document
                .update_selection(selection.start, selection.end);
            painted(
                &mut self.editor,
                &self.document,
                320.0,
                1.0,
                spelling_style(),
            );
            (selection.start, selection.end)
        }
    }

    /// A busy app gets to them late.
    #[test]
    fn clicks_count_by_when_they_were_made() {
        for (first_waited, second_waited, count) in [(200, 0, 2), (900, 700, 2), (900, 0, 1)] {
            for touch in [false, true] {
                let mut editor = CosmicComposeEditor::default();
                let mut click = |waited| {
                    editor.click_count =
                        editor.next_click_count(5.0, 5.0, touch, Duration::from_millis(waited));
                    editor.click_count
                };
                click(first_waited);
                assert_eq!(
                    click(second_waited),
                    count,
                    "{first_waited} ms and {second_waited} ms, touch {touch}"
                );
            }
        }
    }

    /// A finger doesn't come down twice at one place.
    #[test]
    fn the_second_of_two_taps_may_be_beside_the_first() {
        let near = MULTI_TAP_DISTANCE - 1.0;
        for (touch, (right, down), count) in [
            (true, (near, 0.0), 2),
            (true, (0.0, -near), 2),
            (true, (near + 2.0, 0.0), 1),
            (true, (near, near), 1),
            (false, (near, 0.0), 1),
        ] {
            let mut editor = CosmicComposeEditor::default();
            let mut tap = |right: f32, down: f32| {
                editor.click_count =
                    editor.next_click_count(50.0 + right, 50.0 + down, touch, Duration::ZERO);
                editor.click_count
            };
            tap(0.0, 0.0);
            let about = format!("{right}, {down} px, touch {touch}");
            assert_eq!(tap(right, down), count, "{about}");
            // The third one counts from the first as well.
            if count == 2 {
                assert_eq!(tap(right * 2.0, down * 2.0), 1, "{about}, and again");
            }
        }
    }

    #[test]
    fn a_double_click_takes_the_word_it_lands_on() {
        // A click left of a letter's middle puts the cursor before it, and right of it behind it.
        // At the first and at the last letter that is an end of the word.
        for (offset, along) in [(4, 0.2), (7, 0.5), (10, 0.8)] {
            let mut text = PressedText::with("Ask Roadmap today");
            text.point("down", offset, along);
            assert_eq!(text.point("down", offset, along), (4, 11), "{offset}");
        }
        // From right to left, the cursor goes before a letter that is clicked right of its middle.
        for (offset, along) in [(7, 0.8), (9, 0.5), (11, 0.2)] {
            let mut text = PressedText::with("שאל מפה היום");
            text.point("down", offset, along);
            assert_eq!(text.point("down", offset, along), (7, 13), "{offset}");
        }
        // Chinese has no spaces between them.
        for along in [0.2, 0.8] {
            let mut text = PressedText::with("世界地图");
            text.point("down", 3, along);
            assert_eq!(text.point("down", 3, along), (3, 6), "{along}");
        }
    }

    /// Double-clicking takes the word, the spaces or the mark the pointer is on, at either half
    /// of a letter, and never the word beside it (#1523).
    #[test]
    fn a_double_click_selects_only_what_is_under_the_pointer() {
        for (content, offset, along, expected) in [
            ("alpha beta", 0, 0.25, "alpha"),
            ("alpha beta", 2, 0.75, "alpha"),
            ("alpha beta", 4, 0.75, "alpha"),
            ("alpha beta", 5, 0.25, " "),
            ("alpha beta", 5, 0.75, " "),
            ("alpha beta", 6, 0.25, "beta"),
            ("alpha beta", 9, 0.75, "beta"),
            ("alpha, beta", 5, 0.25, ","),
            ("alpha, beta", 5, 0.75, ","),
            ("alpha  beta", 5, 0.25, "  "),
            ("alpha  beta", 6, 0.75, "  "),
            // From right to left, the left half of a letter is its end.
            ("שאל מפה", 4, 0.25, "שאל"),
            ("שאל מפה", 6, 0.25, " "),
            ("שאל מפה", 6, 0.75, " "),
            ("שאל מפה", 7, 0.75, "מפה"),
        ] {
            let mut text = PressedText::with(content);
            text.point("down", offset, along);
            let (start, end) = text.point("down", offset, along);
            let taken = &content[start as usize..end as usize];
            assert_eq!(taken, expected, "{along} of byte {offset} of {content:?}");
        }
    }

    /// A finger covers more than a letter, so a word that it touches comes before a space.
    #[test]
    fn a_double_tap_beside_a_word_takes_the_word() {
        for (content, offset, along, expected) in [
            ("alpha beta", 5, 0.25, (0, 5)),
            ("alpha beta", 5, 0.75, (6, 10)),
            ("alpha, beta", 5, 0.25, (0, 5)),
            ("alpha, beta", 5, 0.75, (5, 6)),
            ("alpha   beta", 6, 0.25, (5, 8)),
        ] {
            let mut text = PressedText::with(content);
            text.touch = true;
            text.point("down", offset, along);
            let taken = text.point("down", offset, along);
            assert_eq!(taken, expected, "{along} of byte {offset} of {content:?}");
        }
    }

    /// Behind the end of a row, the next word is in the row below.
    #[test]
    fn a_double_tap_behind_a_row_takes_its_last_word() {
        for part in ["Roadmap ", "well-known-", "世界"] {
            let content = part.repeat(200 / part.chars().count());
            let mut text = PressedText::with(&content);
            text.touch = true;
            text.point("down", 0, 0.2);
            let rows = text.editor.editor.with_buffer(|buffer| {
                let rows = buffer.layout_runs().map(|run| {
                    let start = run.glyphs.first().unwrap().start;
                    (run.line_top + run.line_height / 2.0, start)
                });
                rows.collect::<Vec<_>>()
            });
            assert!(rows.len() > 2, "{part:?} wraps");
            for pair in rows.windows(2) {
                let ((y, start), (_, next)) = (pair[0], pair[1]);
                // The row before is so near that these would go on with the taps there.
                text.point_at("down", 1.0, y);
                text.point_at("down", 319.0, y);
                let (from, to) = text.point_at("down", 319.0, y);
                let about = format!("{from}..{to} of {part:?} in the row from {start} to {next}");
                assert!((start..next).contains(&(from as usize)), "{about}");
                assert!(from < to && to as usize <= next, "{about}");
                let taken = &content[from as usize..to as usize];
                assert!(taken.contains(char::is_alphanumeric), "{about}: {taken:?}");
            }
        }
    }

    #[test]
    fn a_drag_after_a_double_click_goes_by_words() {
        let mut text = PressedText::with("Ask Roadmap today");
        text.point("down", 7, 0.5);
        text.point("down", 7, 0.5);
        // A hand is never quite still, and the word stays whole.
        assert_eq!(text.point("move", 7, 0.7), (4, 11));
        assert_eq!(text.point("move", 13, 0.5), (4, 17));
        assert_eq!(text.point("move", 1, 0.5), (11, 0));
        assert_eq!(text.point("move", 6, 0.5), (4, 11));
        // A space is a step of its own, and a pressed one stays too.
        assert_eq!(text.point("move", 11, 0.5), (4, 12));
        let mut text = PressedText::with("alpha beta");
        text.point("down", 5, 0.25);
        assert_eq!(text.point("down", 5, 0.25), (5, 6));
        assert_eq!(text.point("move", 5, 0.75), (5, 6));
        assert_eq!(text.point("move", 7, 0.5), (5, 10));
        assert_eq!(text.point("move", 2, 0.5), (6, 0));
    }

    #[test]
    fn a_finger_held_on_android_selects_the_word_there_and_goes_on_by_words() {
        let mut text = PressedText::with("Ask Roadmap today");
        text.touch = true;
        assert_eq!(text.point("hold", 7, 0.2), (4, 11));
        assert_eq!(text.point("move", 7, 0.7), (4, 11));
        assert_eq!(text.point("move", 13, 0.5), (4, 17));
        assert_eq!(text.point("move", 1, 0.5), (11, 0));
        // Where words touch it is the one under the finger, at either half of a letter.
        for along in [0.2, 0.8] {
            let mut text = PressedText::with("世界地图");
            text.touch = true;
            assert_eq!(text.point("hold", 3, along), (3, 6), "{along}");
        }
        // Beside the text it only places the cursor.
        for (content, x, lines, selected) in [
            ("Ask Roadmap", 300.0, 0.5, (11, 11)),
            ("Ask\n\nRoadmap", 1.0, 1.5, (4, 4)),
        ] {
            let mut text = PressedText::with(content);
            text.touch = true;
            let found = text.point_at("hold", x, lines * text.line_height());
            assert_eq!(found, selected, "{content:?}");
        }
    }

    /// Just below the text it means the last line, and farther down the end, as a tap does.
    #[test]
    fn a_finger_held_below_the_text_means_its_last_line_only_there() {
        for (lines, held, forward, back) in [
            (1.5, (12, 17), (12, 23), (17, 4)),
            (2.1, (12, 17), (12, 23), (17, 4)),
            (2.9, (12, 17), (12, 23), (17, 4)),
            (3.1, (23, 23), (23, 23), (23, 23)),
            (9.0, (23, 23), (23, 23), (23, 23)),
        ] {
            let mut text = PressedText::with("Ask\nRoadmap today again");
            text.touch = true;
            let y = lines * text.line_height();
            let [first, second, third] = [4, 12, 18].map(|letter| text.place(letter, 0.5).0);
            assert_eq!(text.point_at("hold", second, y), held, "{lines}");
            assert_eq!(text.point_at("move", third, y), forward, "{lines}");
            assert_eq!(text.point_at("move", first, y), back, "{lines}");
        }
    }

    #[test]
    fn a_finger_on_ios_leaves_the_selection_alone_that_it_is_on() {
        for (offset, along) in [(4, 0.2), (7, 0.5), (10, 0.8)] {
            let mut text = PressedText::with("Ask Roadmap today");
            text.document.update_selection(4, 11);
            assert_eq!(text.point("touch", offset, along), (4, 11), "{offset}");
        }
        let mut text = PressedText::with("Ask Roadmap today");
        text.document.update_selection(4, 11);
        assert_eq!(text.point("touch", 13, 0.2), (13, 13));
        // A second tap takes the word.
        text.document.update_selection(0, 17);
        assert_eq!(text.point("touch", 7, 0.5), (0, 17));
        assert_eq!(text.point("touch", 7, 0.5), (4, 11));
        assert_eq!(text.point("move", 13, 0.5), (4, 17));
        // Beside the text, above it and below it there is none.
        for (x, y) in [(300.0, 5.0), (30.0, 200.0), (-6.0, 5.0), (30.0, -6.0)] {
            let mut text = PressedText::with("Ask Roadmap today");
            text.document.update_selection(0, 17);
            let (start, end) = text.point_at("touch", x, y);
            assert_eq!(start, end, "{x}, {y}");
        }
    }

    #[test]
    fn a_drag_after_a_click_goes_by_letters() {
        let mut text = PressedText::with("Ask Roadmap today");
        assert_eq!(text.point("down", 4, 0.2), (4, 4));
        assert_eq!(text.point("move", 4, 0.3), (4, 4));
        assert_eq!(text.point("move", 6, 0.8), (4, 7));
        assert_eq!(text.point("move", 13, 0.2), (4, 13));
        assert_eq!(text.point("move", 1, 0.2), (4, 1));
    }

    #[test]
    fn a_drag_after_a_triple_click_goes_by_paragraphs() {
        let mut text = PressedText::with("one two\nthree four\nnext");
        for _ in 0..2 {
            text.point("down", 14, 0.5);
        }
        assert_eq!(text.point("down", 14, 0.5), (8, 18));
        assert_eq!(text.point("move", 9, 0.5), (8, 18));
        assert_eq!(text.point("move", 20, 0.5), (8, 23));
        assert_eq!(text.point("move", 5, 0.5), (18, 0));
    }

    /// They wrap between words, and where no space parts the lines.
    const LINK: &str =
        "The dog jumps over https://example.org/a/link/without/any/space.\n\nThe end";
    const HEBREW: &str = "שלום אבגדהוזחטיכלמנסעפצקרשתאבגדהוזחטיכלמנסעפצקרשת\n\nסוף";
    /// Most scales put every other line between two pixels.
    const SHOWN: [(&str, f32); 4] = [(LINK, 1.0), (LINK, 1.25), (LINK, 2.625), (HEBREW, 2.625)];

    /// A letter as it shows, in logical pixels.
    #[derive(Clone, Copy, Debug)]
    struct Letter {
        start: i32,
        end: i32,
        place: LogicalRect,
        rtl: bool,
    }

    impl Letter {
        /// So much of its width from the edge that it is read from.
        fn along(&self, part: f32) -> f32 {
            let part = if self.rtl { 1.0 - part } else { part };
            self.place.min_x() + self.place.width() * part
        }
    }

    fn letters(editor: &CosmicComposeEditor, scale: f32) -> Vec<Letter> {
        editor.editor.with_buffer(|buffer| {
            let mut letters = Vec::new();
            for run in buffer.layout_runs() {
                for glyph in run.glyphs {
                    let place = LogicalRect::new(
                        LogicalPoint::new(glyph.x, run.line_top),
                        LogicalSize::new(glyph.w, run.line_height),
                    );
                    let offset = |index| {
                        let cursor = Cursor::new(run.line_i, index);
                        editor.paragraphs.document_offset(cursor)
                    };
                    letters.push(Letter {
                        start: offset(glyph.start),
                        end: offset(glyph.end),
                        place: place / scale,
                        rtl: run.rtl,
                    });
                }
            }
            letters.sort_by_key(|letter| letter.start);
            letters
        })
    }

    #[test]
    fn a_letter_is_found_by_its_place_from_the_caret() {
        for (text, scale) in SHOWN {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            let mut editor = CosmicComposeEditor::default();
            for caret in (0..=text.len() as i32).step_by(12) {
                document.update_selection(caret, caret);
                painted(&mut editor, &document, 160.0, scale, spelling_style());
                let (x, y, _) = editor.caret_geometry(scale);
                for letter in letters(&editor, scale) {
                    let place = LogicalPoint::new(letter.along(0.1), letter.place.center().y);
                    let found = editor.offset_at(LogicalPoint::new(place.x - x, place.y - y));
                    let about = format!("{letter:?} from {caret} at {scale}");
                    assert_eq!(found, Some(letter.start as usize), "{about}");
                }
            }
        }
    }

    #[test]
    fn the_places_of_letters_count_what_is_being_composed() {
        for (before, after) in [
            ("今日は、", "です"),
            ("one two\n", " three"),
            ("שלום ", " סוף"),
        ] {
            let mut document = RichComposeDocument::default();
            document.load(&[before, after].concat(), 0, 0);
            let caret = before.len() as i32;
            document.update_selection(caret, caret);
            let composed = "てんき";
            let mut editor = CosmicComposeEditor::default();
            let selection = document.selection();
            editor.ensure_layout(&document, selection, 160.0, 2.0, spelling_style(), composed);
            editor.set_selection(selection);

            let shown = [before, composed, after].concat();
            for (offset, letter) in shown.char_indices().filter(|(_, letter)| *letter != '\n') {
                let end = offset + letter.len_utf8();
                let left = editor.cursor_rect_at(offset, Affinity::After).unwrap();
                let right = editor.cursor_rect_at(end, Affinity::Before).unwrap();
                let place = left.center().lerp(right.center(), 0.2);
                assert_eq!(editor.offset_at(place), Some(offset), "{letter} in {shown}");
            }
        }
    }

    #[test]
    fn the_cursor_shows_where_it_is_in_what_is_being_composed() {
        let mut document = RichComposeDocument::default();
        document.load("Say to them", 4, 4);
        let mut editor = CosmicComposeEditor::default();
        let mut caret = |composed: &str, at| {
            editor.put_cursor_in_preedit(at);
            let selection = document.selection();
            editor.ensure_layout(&document, selection, 320.0, 2.0, spelling_style(), composed);
            editor.set_selection(selection);
            editor.caret_geometry(2.0).0
        };
        let nothing = caret("", None);
        let end = caret("nihao ", None);
        let places = [0, 2, 5, 6].map(|at| caret("nihao ", Some(at)));
        assert!(places.is_sorted_by(|one, next| one < next), "{places:?}");
        assert_eq!((places[0], places[3]), (nothing, end));
        // The text may already have the next letter, or have lost one.
        assert_eq!(caret("nihao ", Some(9)), end);
        assert_eq!(caret("", Some(2)), nothing);
        assert_eq!(caret("nihao ", None), end);
    }

    #[test]
    fn a_selection_starts_on_the_line_with_its_first_letter() {
        for (text, scale) in SHOWN {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            let mut editor = CosmicComposeEditor::default();
            painted(&mut editor, &document, 160.0, scale, spelling_style());
            let letters = letters(&editor, scale);
            let mut lines = 0;
            for (at, first) in letters.iter().enumerate() {
                let line = first.place.min_y();
                if at > 0 && letters[at - 1].place.min_y() == line {
                    continue;
                }
                lines += 1;
                let last = letters[at + 1];
                for (anchor, cursor) in [(first.start, last.end), (last.end, first.start)] {
                    document.update_selection(anchor, cursor);
                    painted(&mut editor, &document, 160.0, scale, spelling_style());
                    let (x, y, _) = editor.caret_geometry(scale);
                    let (cursor_rect, anchor_rect) = editor.cursor_and_anchor().unwrap();
                    let (starts, ends) = if anchor < cursor {
                        (anchor_rect, cursor_rect)
                    } else {
                        (cursor_rect, anchor_rect)
                    };
                    for (shown, edge) in [(starts, first.along(0.0)), (ends, last.along(1.0))] {
                        let about = format!("{shown:?} from {anchor} to {cursor} at {scale}");
                        assert!((shown.min_x() + x - edge).abs() < 0.1, "{about}");
                        assert!((shown.min_y() + y - line).abs() < 0.1, "{about}");
                        assert_eq!(shown.height(), first.place.height(), "{about}");
                    }
                }
            }
            assert!(lines > 3, "{text} wraps");
        }
    }

    #[test]
    fn a_pressed_image_stays_selected_as_the_pointer_moves() {
        let mut document = RichComposeDocument::default();
        document.load("ab", 1, 1);
        document.insert_image(InlineImage::from_file_bytes(red_png(40, 30), "").unwrap());
        let mut text = PressedText::new(document);
        assert_eq!(text.point("down", 1, 0.2), (1, 4));
        assert_eq!(text.point("move", 1, 0.3), (1, 4));
        assert_eq!(text.point("move", 4, 0.8), (1, 5));
        assert_eq!(text.point("move", 0, 0.2), (4, 0));
    }

    #[test]
    fn a_press_in_the_margin_beside_a_picture_places_the_cursor() {
        for (kind, touch) in [("down", false), ("down", true), ("touch", true)] {
            let press = |right: f32, down: f32| {
                let mut document = RichComposeDocument::default();
                document.load("ab", 0, 0);
                let picture = InlineImage::from_file_bytes(red_png(40, 30), "").unwrap();
                document.insert_image(picture);
                let mut text = PressedText::new(document);
                text.touch = touch;
                let (x, y) = text.place(0, 0.0);
                text.point_at(kind, x + right, y + down)
            };
            assert_eq!(press(4.0, 0.0), (0, 3), "{kind}, on the picture");
            assert_eq!(press(-4.0, 0.0), (0, 0), "{kind}, left of it");
            assert_eq!(press(4.0, -100.0), (0, 0), "{kind}, above it");
        }
    }

    #[test]
    fn a_double_click_goes_by_the_word_boundaries_of_unicode() {
        // What it takes before and after the place with the bar.
        for (text, before, after) in [
            ("fo|o bar", "foo", "foo"),
            ("foo| bar", "foo", " "),
            ("foo |bar", " ", "bar"),
            ("foo | bar", "  ", "  "),
            ("foo \u{a0}|\t bar", " \u{a0}\t ", " \u{a0}\t "),
            ("foo |", " ", " "),
            ("| foo", " ", " "),
            ("|", "", ""),
            (".|..", ".", "."),
            ("don|'t", "don't", "don't"),
            ("1,|234.5 kg", "1,234.5", "1,234.5"),
            ("a mo|t\u{202f}! b", "mot\u{202f}", "mot\u{202f}"),
            ("a 10\u{202f}|000 b", "10\u{202f}000", "10\u{202f}000"),
            ("ana|@example.org", "ana", "@"),
            ("ana@exam|ple.org", "example.org", "example.org"),
            ("well|-known", "well", "-"),
            // A family, a skin tone and a flag, each of several characters.
            ("a 👨\u{200d}👩\u{200d}👧| b", "👨\u{200d}👩\u{200d}👧", " "),
            ("👍🏽|👍", "👍🏽", "👍"),
            ("🇧🇪|🇳🇱", "🇧🇪", "🇳🇱"),
            // Each ideograph is a word. Thai words need a dictionary, which these rules don't
            // have, so a letter goes with its marks.
            ("世|界", "世", "界"),
            ("ที่|นี่", "ที่", "นี่"),
        ] {
            let offset = text.find('|').unwrap();
            let text = text.replace('|', "");
            for (affinity, expected) in [(Affinity::Before, before), (Affinity::After, after)] {
                let found = &text[word_at(&text, offset, affinity, false, false)];
                assert_eq!(found, expected, "{text:?} at {offset}, {affinity:?}");
            }
        }
    }

    #[test]
    fn lazy_editor_releases_fonts_without_discarding_document_history() {
        let mut editor = LazyComposeEditor::default();
        assert!(editor.0.get().is_none());
        editor.release();
        assert!(editor.0.get().is_none());
        let mut document = RichComposeDocument::default();
        document.synchronize("draft", 5, 5);
        document.insert_text(" preserved");
        editor.reset();
        assert!(editor.0.get().is_some());
        editor.release();
        assert!(editor.0.get().is_none());
        assert_eq!(document.text(), "draft preserved");
        document.history("undo").unwrap();
        assert_eq!(document.text(), "draft");
        editor.reset();
        assert!(editor.0.get().is_some());
    }

    #[test]
    fn the_field_over_a_text_asks_only_an_editor_that_is_there() {
        let editor = Rc::new(RefCell::new(LazyComposeEditor::default()));
        let drawn = LazyComposeEditor::drawn_text(&editor, || false);
        let place = LogicalPoint::default();
        let answers = || {
            let ends = drawn.cursor_and_anchor().is_some();
            assert_eq!(drawn.byte_offset_for_position(place).is_some(), ends);
            ends
        };
        assert!(!answers());
        assert!(editor.borrow().0.get().is_none(), "no fonts for that");

        let mut document = RichComposeDocument::default();
        document.load("draft", 0, 5);
        let style = spelling_style();
        painted(&mut editor.borrow_mut(), &document, 320.0, 1.0, style);
        assert!(answers());
        let busy = editor.borrow_mut();
        assert!(!answers());
        drop(busy);
        editor.borrow_mut().release();
        assert!(!answers());
        drop(editor);
        assert!(!answers());
    }

    #[test]
    fn bundled_ui_font_is_registered_for_the_compose_renderer() {
        let surface = CosmicComposeEditor::default();
        let has_ui_font = surface.font_system.db().faces().any(|face| {
            face.families
                .iter()
                .any(|(family, _)| family == UI_FONT_FAMILY)
        });

        assert!(has_ui_font, "{UI_FONT_FAMILY} is missing from cosmic-text");
    }

    /// The tiles as one picture, premultiplied RGBA.
    fn picture(rendered: &RenderedComposeEditor) -> Vec<u8> {
        rendered
            .tiles
            .iter()
            .flat_map(|tile| {
                let pixels = tile.image.to_rgba8_premultiplied().unwrap();
                pixels.as_bytes().to_vec()
            })
            .collect()
    }

    /// How many of `after`'s tiles are new since `before`.
    fn repainted(before: &RenderedComposeEditor, after: &RenderedComposeEditor) -> usize {
        after
            .tiles
            .iter()
            .filter(|tile| !before.tiles.iter().any(|old| old.image == tile.image))
            .count()
    }

    /// Check both the IME preedit and the committed text in a fixed-width reply.
    fn assert_visible_plain_text_reply(editor: &mut CosmicComposeEditor, text: &str) {
        let mut document = RichComposeDocument::default();
        let style = ComposeEditorStyle {
            fixed_width: true,
            ..spelling_style()
        };
        for preedit in [text, ""] {
            if preedit.is_empty() {
                let end = text.len() as i32;
                document.synchronize_key_edit(text, end, end, "");
            }
            let rendered = editor.render(
                &document,
                document.selection(),
                320.0,
                120.0,
                0.0,
                1.0,
                style,
                preedit,
            );
            editor.editor.with_buffer(|buffer| {
                let mut glyphs = buffer.layout_runs().flat_map(|run| run.glyphs);
                for ch in text.chars() {
                    let glyph = glyphs.next().unwrap();
                    assert_ne!(glyph.glyph_id, 0, "missing {ch}");
                    assert!(glyph.w.is_finite() && glyph.w > 0.0, "{ch}: {}", glyph.w);
                }
            });
            assert!(picture(&rendered).iter().any(|byte| *byte > 0));
        }
    }

    #[test]
    fn fixed_width_replies_fall_back_to_han_outlines() {
        let mut db = cosmic_text::fontdb::Database::new();
        let faces = db.load_font_source(Source::Binary(Arc::new(
            include_bytes!("../resources/test-fonts/ComposerFallback.ttc").as_slice(),
        )));
        let &[fixed, outline, bitmap] = faces.as_slice() else {
            panic!("expected three faces in the composer test collection");
        };
        assert!(db.face(bitmap).unwrap().monospaced);
        crate::installed_fonts::remove_bitmap_only_monospace_fonts(&mut db);
        assert!(db.face(bitmap).is_none());
        assert!(db.face(fixed).unwrap().monospaced);
        assert!(db.face(outline).is_some());

        db.set_monospace_family("Flectar Mono Test");
        let fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
        let mut editor = CosmicComposeEditor::with_fonts(fonts);
        for text in ["漢", "〇", "E漢〇F"] {
            assert_visible_plain_text_reply(&mut editor, text);
        }
        editor.editor.with_buffer(|buffer| {
            let fonts = buffer
                .layout_runs()
                .flat_map(|run| run.glyphs)
                .map(|glyph| glyph.font_id)
                .collect::<Vec<_>>();
            assert_eq!(fonts, [fixed, outline, outline, fixed]);
        });
    }

    /// The system's emoji font can have its colors in version 1 of the `COLR` table alone.
    #[test]
    fn an_emoji_shows_with_a_colrv1_font() {
        let mut db = cosmic_text::fontdb::Database::new();
        for font in [
            include_bytes!("../resources/test-fonts/NotoColorEmoji-COLRv1.ttf").as_slice(),
            include_bytes!(
                "../resources/fonts/google-sans-flex/GoogleSansFlex-VariableFont_slnt,wdth,wght.ttf"
            ),
        ] {
            db.load_font_source(Source::Binary(Arc::new(font)));
        }
        let fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
        let mut editor = CosmicComposeEditor::with_fonts(fonts);
        let mut document = RichComposeDocument::default();
        let yellow = |pixels: &[[u8; 4]]| {
            pixels
                .iter()
                .filter(|[red, green, blue, _]| *red > 180 && *green > 120 && *blue < 110)
                .count()
        };
        for scale in [1.0, 2.0] {
            document.load("Hello", 0, 0);
            let without = painted(&mut editor, &document, 320.0, scale, spelling_style());
            document.load("Hello 😀", 0, 0);
            let with = painted(&mut editor, &document, 320.0, scale, spelling_style());
            assert_eq!(yellow(&without), 0);
            let shown = yellow(&with);
            assert!(shown > 60, "{shown} pixels of the face at {scale}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn chinese_in_a_fixed_width_plain_text_reply_stays_visible() {
        assert_visible_plain_text_reply(
            &mut CosmicComposeEditor::default(),
            "嘿嘿试试过凤飞飞极乐世界代理费的",
        );
    }

    #[test]
    fn formatted_han_keeps_its_named_font() {
        let mut editor = CosmicComposeEditor::default();
        let mut document = RichComposeDocument::default();
        let text = "漢字";
        document.format("family:Noto Serif CJK SC", text, 0, text.len() as i32);
        painted(&mut editor, &document, 320.0, 1.0, spelling_style());
        editor.editor.with_buffer(|buffer| {
            let attrs = buffer.lines[0].attrs_list().get_span(0);
            assert_eq!(attrs.family, Family::Name("Noto Serif CJK SC"));
        });
    }

    #[test]
    fn typing_repaints_the_line_written_and_what_moves() {
        let mut text = (0..60)
            .map(|line| format!("Line {line} of a longer draft\n"))
            .collect::<String>();
        let mut fresh = CosmicComposeEditor::default();
        for scale in [1.0, 1.1, 1.25, 1.5, 2.0] {
            let mut surface = CosmicComposeEditor::default();
            let mut document = RichComposeDocument::default();
            document.load(&text, 0, 0);
            let mut render = |document: &RichComposeDocument, scroll_y: f32| {
                let render = |surface: &mut CosmicComposeEditor| {
                    surface.render(
                        document,
                        document.selection(),
                        520.0,
                        400.0,
                        scroll_y,
                        scale,
                        spelling_style(),
                        "",
                    )
                };
                let kept = render(&mut surface);
                fresh.reset();
                let fresh = render(&mut fresh);
                let tops = |rendered: &RenderedComposeEditor| {
                    let tiles = rendered.tiles.iter();
                    tiles.map(|tile| (tile.y, tile.height)).collect::<Vec<_>>()
                };
                assert_eq!(tops(&kept), tops(&fresh), "scale {scale}");
                assert!(picture(&kept) == picture(&fresh), "scale {scale}");
                kept
            };
            // The view and what is kept around it, each to a tile.
            let mut shown = render(&document, 300.0);
            let (first, last) = (&shown.tiles[0], shown.tiles.last().unwrap());
            assert!(first.y > 40.0 && first.y <= 300.0 - 180.0, "{}", first.y);
            let end = last.y + last.height;
            assert!((880.0..960.0).contains(&end), "ends at {end}");

            for letter in ["w", "o", "r", "d"] {
                let at = text.find("Line 20").unwrap() + "Line 20".len();
                text.insert_str(at, letter);
                let caret = (at + letter.len()) as i32;
                document.synchronize_key_edit(&text, caret, caret, letter);
                let typed = render(&document, 300.0);
                let count = repainted(&shown, &typed);
                assert!((1..=2).contains(&count), "scale {scale}: {count} tiles");
                shown = typed;
            }
            // The caret is drawn over the tiles.
            document.update_selection(0, 0);
            let moved = render(&document, 300.0);
            assert_eq!(repainted(&shown, &moved), 0, "scale {scale}");
            // Scrolling back and forth keeps what stays in reach.
            let scrolled = render(&document, 336.0);
            assert!(repainted(&moved, &scrolled) <= 2, "scale {scale}");
            assert_eq!(repainted(&scrolled, &render(&document, 330.0)), 0);
            // A new line moves the ones after it.
            let line = text.find("Line 25").unwrap();
            text.insert(line, '\n');
            document.synchronize_key_edit(&text, line as i32 + 1, line as i32 + 1, "\n");
            let split = render(&document, 330.0);
            let below = |tile: &&RenderedComposeTile| tile.y + tile.height > 25.0 * 18.0;
            assert_eq!(
                repainted(&scrolled, &split),
                split.tiles.iter().filter(below).count(),
                "scale {scale}"
            );
            text.remove(line);
        }
    }

    #[test]
    fn a_picture_that_changes_is_painted_again() {
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        let mut surface = CosmicComposeEditor::default();
        let mut render = |document: &RichComposeDocument| {
            let selection = ComposeSelection { start: 0, end: 0 };
            surface.render(
                document,
                selection,
                320.0,
                200.0,
                0.0,
                1.0,
                spelling_style(),
                "",
            )
        };
        document.insert_image(InlineImage::from_file_bytes(red_png(40, 30), "").unwrap());
        let red = render(&document);
        assert_eq!(repainted(&red, &render(&document)), 0);
        // Another picture of the same size in its place.
        let blue = image::RgbaImage::from_pixel(40, 30, image::Rgba([0, 0, 255, 255]));
        let mut file = std::io::Cursor::new(Vec::new());
        blue.write_to(&mut file, image::ImageFormat::Png).unwrap();
        document.load("", 0, 0);
        document.insert_image(InlineImage::from_file_bytes(file.into_inner(), "").unwrap());
        let blue = render(&document);
        assert_eq!(red.content_height, blue.content_height);
        assert!(picture(&red).as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        assert!(
            !picture(&blue)
                .as_chunks::<4>()
                .0
                .contains(&[255, 0, 0, 255])
        );
        assert!(
            picture(&blue)
                .as_chunks::<4>()
                .0
                .contains(&[0, 0, 255, 255])
        );
    }

    #[test]
    fn source_over_blending_stores_premultiplied_rgba() {
        let mut pixel = [0, 0, 0, 0];
        blend_premultiplied(&mut pixel, CosmicColor::rgba(200, 100, 50, 128));
        assert_eq!(pixel, [100, 50, 25, 128]);
    }

    #[test]
    fn selection_color_changes_repaint_without_relayout() {
        let mut document = RichComposeDocument::default();
        document.synchronize("selected phrase and more", 0, 15);
        let base = ComposeEditorStyle {
            text: Color::from_rgb_u8(30, 30, 30),
            link: Color::from_rgb_u8(0, 90, 180),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(183, 55, 49),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        };
        for scale in [1.0, 1.5, 2.0] {
            let mut surface = CosmicComposeEditor::default();
            let draw =
                |surface: &mut CosmicComposeEditor, document: &RichComposeDocument, style| {
                    surface.render(
                        document,
                        document.selection(),
                        320.0,
                        120.0,
                        0.0,
                        scale,
                        style,
                        "",
                    )
                };
            let initial = draw(&mut surface, &document, base);
            let original_layout = surface.layout_key;
            let highlight = ComposeEditorStyle {
                selection: Color::from_argb_u8(140, 220, 70, 40),
                ..base
            };
            assert!(!surface.ensure_layout(
                &document,
                document.selection(),
                320.0,
                scale,
                highlight,
                "",
            ));
            let highlighted = draw(&mut surface, &document, highlight);
            let expected = draw(&mut CosmicComposeEditor::default(), &document, highlight);
            assert_eq!(surface.layout_key, original_layout);
            assert_ne!(picture(&initial), picture(&highlighted));
            assert_eq!(picture(&highlighted), picture(&expected));

            let selected_text = ComposeEditorStyle {
                selected_text: Color::from_rgb_u8(20, 220, 20),
                ..highlight
            };
            assert!(!surface.ensure_layout(
                &document,
                document.selection(),
                320.0,
                scale,
                selected_text,
                "",
            ));
            let recolored = draw(&mut surface, &document, selected_text);
            let expected = draw(
                &mut CosmicComposeEditor::default(),
                &document,
                selected_text,
            );
            assert_eq!(surface.layout_key, original_layout);
            assert_ne!(picture(&highlighted), picture(&recolored));
            assert_eq!(picture(&recolored), picture(&expected));

            document.update_selection(15, 15);
            let collapsed = draw(&mut surface, &document, selected_text);
            let backing = collapsed.tiles[0].image.to_rgba8_premultiplied().unwrap();
            let no_selection = draw(&mut surface, &document, base);
            let unchanged = no_selection.tiles[0]
                .image
                .to_rgba8_premultiplied()
                .unwrap();
            assert!(std::ptr::eq(backing.as_bytes(), unchanged.as_bytes()));
            assert_eq!(surface.layout_key, original_layout);
            document.update_selection(0, 15);
        }
    }

    #[test]
    fn misspellings_are_underlined_under_their_words_only() {
        let mut document = RichComposeDocument::default();
        document.load("Teh cat sat", 0, 0);
        document.update_selection(11, 11);
        let style = ComposeEditorStyle {
            text: Color::from_rgb_u8(30, 30, 30),
            link: Color::from_rgb_u8(0, 90, 180),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(255, 0, 0),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        };
        for scale in [1.0, 2.0] {
            let render = |surface: &mut CosmicComposeEditor| {
                let rendered = surface.render(
                    &document,
                    document.selection(),
                    320.0,
                    120.0,
                    0.0,
                    scale,
                    style,
                    "",
                );
                picture(&rendered)
            };
            let mut plain = CosmicComposeEditor::default();
            let mut marked = CosmicComposeEditor::default();
            let without = render(&mut plain);
            let teh = 0.."Teh".len();
            marked.set_misspellings(&document, document.revision(), vec![teh]);
            let with = render(&mut marked);
            let [squiggle] = marked.squiggles[..] else {
                panic!("one squiggle expected, got {:?}", marked.squiggles);
            };
            let width = (320.0 * scale).ceil() as usize;
            let changed: Vec<(usize, usize)> = with
                .as_chunks::<4>()
                .0
                .iter()
                .zip(without.as_chunks::<4>().0)
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(i, _)| (i % width, i / width))
                .collect();
            assert!(!changed.is_empty());
            for (x, y) in changed {
                assert!(
                    x as f32 >= squiggle.left - 1.0 && x as f32 <= squiggle.right + 1.0,
                    "pixel {x},{y} outside {squiggle:?}"
                );
                assert!(
                    y as f32 >= squiggle.baseline,
                    "pixel {x},{y} above {squiggle:?}"
                );
            }
            // The word "cat" after it stays clear.
            let cat = document.text().find("cat").unwrap();
            assert!(squiggle.right < marked.glyph_left(cat));

            // Taking the misspelling back repaints the plain text.
            marked.set_misspellings(&document, document.revision(), Vec::new());
            assert_eq!(render(&mut marked), without);
        }
    }

    #[test]
    fn moves_other_than_left_and_right_go_on_from_a_selection() {
        let style = ComposeEditorStyle {
            text: Color::from_rgb_u8(30, 30, 30),
            link: Color::from_rgb_u8(0, 90, 180),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(183, 55, 49),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        };
        let mut document = RichComposeDocument::default();
        document.synchronize("abc def\nsecond line", 0, 0);
        let mut surface = CosmicComposeEditor::default();
        let mut press = |selection: ComposeSelection, key: &str| {
            surface
                .handle_navigation(
                    &document, selection, 520.0, 1.0, style, "", key, false, false, false, false,
                )
                .unwrap()
        };
        let abc = ComposeSelection { start: 0, end: 3 };
        let def = ComposeSelection { start: 4, end: 7 };
        // Right and Left collapse to the selection's end and start.
        assert_eq!(
            press(abc, "\u{f703}"),
            ComposeSelection { start: 3, end: 3 }
        );
        assert_eq!(
            press(def, "\u{f702}"),
            ComposeSelection { start: 4, end: 4 }
        );
        // End and Home reach the ends of the line; Down the next line.
        assert_eq!(
            press(abc, "\u{f72b}"),
            ComposeSelection { start: 7, end: 7 }
        );
        assert_eq!(
            press(def, "\u{f729}"),
            ComposeSelection { start: 0, end: 0 }
        );
        let down = press(abc, "\u{f701}");
        assert!(down.start == down.end && down.start > 8, "{down:?}");
    }

    #[test]
    fn selection_repaints_nearby_tiles_and_matches_full_render() {
        let text = (0..160)
            .map(|line| format!("Line {line} with some draft text\n"))
            .collect::<String>();
        let start = text.find("Line 95").unwrap() as i32;
        let end = start + "Line 95 with".len() as i32;
        let style = ComposeEditorStyle {
            text: Color::from_rgb_u8(30, 30, 30),
            link: Color::from_rgb_u8(0, 90, 180),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(183, 55, 49),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        };
        for scale in [1.0, 1.5, 2.0] {
            let mut document = RichComposeDocument::default();
            document.synchronize(&text, 0, 0);
            let mut surface = CosmicComposeEditor::default();
            let initial = surface.render(
                &document,
                document.selection(),
                520.0,
                900.0,
                1600.0,
                scale,
                style,
                "",
            );
            let selection = document.update_selection(start, end);
            let updated =
                surface.render(&document, selection, 520.0, 900.0, 1600.0, scale, style, "");
            let mut fresh = CosmicComposeEditor::default();
            let expected =
                fresh.render(&document, selection, 520.0, 900.0, 1600.0, scale, style, "");
            assert_eq!(initial.tiles.len(), updated.tiles.len());
            assert_eq!(updated.tiles.len(), expected.tiles.len());
            let mut preserved = 0;
            let mut repainted = 0;
            for ((before, after), full) in initial
                .tiles
                .iter()
                .zip(&updated.tiles)
                .zip(&expected.tiles)
            {
                assert_eq!(after.y, full.y);
                let before_buffer = before.image.to_rgba8_premultiplied().unwrap();
                let after_buffer = after.image.to_rgba8_premultiplied().unwrap();
                let full_buffer = full.image.to_rgba8_premultiplied().unwrap();
                assert_eq!(
                    after_buffer.as_bytes(),
                    full_buffer.as_bytes(),
                    "scale={scale}, tile_y={}",
                    after.y
                );
                if std::ptr::eq(before_buffer.as_bytes(), after_buffer.as_bytes()) {
                    preserved += 1;
                } else {
                    repainted += 1;
                }
            }
            assert!(
                preserved > 0,
                "scale={scale}: unrelated tiles were repainted"
            );
            assert!(
                repainted > 0,
                "scale={scale}: selection tiles were not repainted"
            );

            // The navigation handler changes Cosmic Text before the document
            // selection is published back to the surface.
            let next = surface
                .handle_navigation(
                    &document, selection, 520.0, scale, style, "", "\u{f702}", false, false, false,
                    false,
                )
                .unwrap();
            let collapsed = document.update_selection(next.start, next.end);
            let after_collapse =
                surface.render(&document, collapsed, 520.0, 900.0, 1600.0, scale, style, "");
            let mut fresh = CosmicComposeEditor::default();
            let full_collapse =
                fresh.render(&document, collapsed, 520.0, 900.0, 1600.0, scale, style, "");
            let mut preserved_after_collapse = 0;
            for (after, full) in after_collapse.tiles.iter().zip(&full_collapse.tiles) {
                assert_eq!(after.y, full.y);
                assert_eq!(
                    after.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                    full.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                    "scale={scale}, collapsed tile_y={}",
                    after.y
                );
            }
            for (before, after) in updated.tiles.iter().zip(&after_collapse.tiles) {
                let before = before.image.to_rgba8_premultiplied().unwrap();
                let after = after.image.to_rgba8_premultiplied().unwrap();
                if std::ptr::eq(before.as_bytes(), after.as_bytes()) {
                    preserved_after_collapse += 1;
                }
            }
            assert!(
                preserved_after_collapse > 0,
                "scale={scale}: collapse cleared all tiles"
            );

            let far_end = text.find("Line 120").unwrap() as i32 + "Line 120 with".len() as i32;
            let reverse_multiline = document.update_selection(far_end, start);
            let after_drag = surface.render(
                &document,
                reverse_multiline,
                520.0,
                900.0,
                1600.0,
                scale,
                style,
                "",
            );
            let mut fresh = CosmicComposeEditor::default();
            let full_drag = fresh.render(
                &document,
                reverse_multiline,
                520.0,
                900.0,
                1600.0,
                scale,
                style,
                "",
            );
            for (after, full) in after_drag.tiles.iter().zip(&full_drag.tiles) {
                assert_eq!(after.y, full.y);
                assert_eq!(
                    after.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                    full.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                    "scale={scale}, drag tile_y={}",
                    after.y
                );
            }
        }
    }

    #[test]
    fn wrapped_selection_tiles_match_full_render() {
        let text = "wideword ".repeat(450);
        let style = ComposeEditorStyle {
            text: Color::from_rgb_u8(30, 30, 30),
            link: Color::from_rgb_u8(0, 90, 180),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(183, 55, 49),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        };
        for scale in [1.0, 1.5, 2.0] {
            let mut document = RichComposeDocument::default();
            document.synchronize(&text, 0, 0);
            let mut surface = CosmicComposeEditor::default();
            let initial = surface.render(
                &document,
                document.selection(),
                280.0,
                600.0,
                350.0,
                scale,
                style,
                "",
            );
            let selection = document.update_selection(1300, 1330);
            let updated =
                surface.render(&document, selection, 280.0, 600.0, 350.0, scale, style, "");
            let mut fresh = CosmicComposeEditor::default();
            let expected =
                fresh.render(&document, selection, 280.0, 600.0, 350.0, scale, style, "");
            assert_eq!(updated.tiles.len(), expected.tiles.len());
            let mut preserved = 0;
            let mut repainted = 0;
            for ((before, after), full) in initial
                .tiles
                .iter()
                .zip(&updated.tiles)
                .zip(&expected.tiles)
            {
                if std::ptr::eq(
                    before.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                    after.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                ) {
                    preserved += 1;
                } else {
                    repainted += 1;
                }
                assert_eq!(after.y, full.y);
                assert_eq!(
                    after.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                    full.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                    "scale={scale}, wrapped tile_y={}",
                    after.y
                );
            }
            assert!(
                preserved > 0,
                "scale={scale}: wrapping repainted every tile"
            );
            assert!(repainted > 0, "scale={scale}: selection failed to repaint");
            println!("wrapped selection scale={scale} preserved={preserved} repainted={repainted}");
        }
    }

    #[test]
    fn mixed_direction_selection_and_preedit_tiles_match_full_render() {
        let text = (0..50)
            .map(|line| format!("Row {line}: café e\u{301} العربية 👩‍💻 text that wraps\n"))
            .collect::<String>();
        let start = text.find("Row 6:").unwrap() as i32;
        let end = text.find("Row 12:").unwrap() as i32;
        let style = ComposeEditorStyle {
            text: Color::from_rgb_u8(30, 30, 30),
            link: Color::from_rgb_u8(0, 90, 180),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(183, 55, 49),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        };
        for scale in [1.0, 1.5, 2.0] {
            let mut document = RichComposeDocument::default();
            document.synchronize(&text, 0, 0);
            let mut surface = CosmicComposeEditor::default();
            surface.render(
                &document,
                document.selection(),
                280.0,
                700.0,
                128.0,
                scale,
                style,
                "",
            );
            for (anchor, cursor, preedit) in [
                (start, end, ""),
                (end, start, ""),
                (start, start, ""),
                (start, start, "世界"),
                (start, end, ""),
                (end, end, ""),
            ] {
                let selection = document.update_selection(anchor, cursor);
                let actual = surface.render(
                    &document, selection, 280.0, 700.0, 128.0, scale, style, preedit,
                );
                let expected = CosmicComposeEditor::default().render(
                    &document, selection, 280.0, 700.0, 128.0, scale, style, preedit,
                );
                assert_eq!(actual.tiles.len(), expected.tiles.len());
                for (actual, expected) in actual.tiles.iter().zip(&expected.tiles) {
                    assert_eq!(actual.y, expected.y);
                    assert_eq!(
                        actual.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                        expected.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                        "scale={scale} anchor={anchor} cursor={cursor} preedit={preedit:?} tile_y={}",
                        actual.y,
                    );
                }
            }
        }
    }

    /// The look of a light theme at scale 1.
    fn test_look() -> TextLook {
        TextLook {
            dark: false,
            metrics: Metrics::new(FONT_SIZE_LOGICAL, LINE_HEIGHT_LOGICAL),
            link: CosmicColor::rgb(0, 90, 180),
            width: 600.0,
            fixed_width: false,
        }
    }

    /// The pictures of all the tables of a message share one limit, and each still shows whole.
    #[test]
    fn many_long_tables_stay_within_the_memory_for_them() {
        let tables = |count: usize| {
            let table = format!(
                "<table width=\"700\"><tr><td>One</td><td>{}</td></tr></table>",
                "<div style=\"height:100px\">Row</div>".repeat(40)
            );
            let html = format!("<p>Hello</p>{}", table.repeat(count));
            let read =
                crate::compose_paste::draft::read(&html, &CharacterStyle::default()).unwrap();
            let mut document = RichComposeDocument::default();
            document.load_read(read.text, read.runs);
            document
        };
        let selection = ComposeSelection { start: 0, end: 0 };
        let show = |document: &RichComposeDocument| {
            let mut editor = CosmicComposeEditor::default();
            let _ = editor.render(
                document,
                selection,
                700.0,
                200.0,
                0.0,
                2.0,
                spelling_style(),
                "",
            );
            let pictures = editor.layout_pictures.values();
            pictures
                .map(|picture| (picture.height, picture.pixels.len()))
                .collect::<Vec<_>>()
        };
        let one = show(&tables(1));
        let many = show(&tables(12));
        assert_eq!((one.len(), many.len()), (1, 12));
        let bytes = |shown: &[(u32, usize)]| shown.iter().map(|(_, bytes)| bytes).sum::<usize>();
        // Each takes 45 MB when it's alone.
        assert!(bytes(&many) < LAYOUT_PICTURE_BYTES + 100_000);
        assert!(bytes(&many) > LAYOUT_PICTURE_BYTES / 2);
        assert!(
            many.iter().all(|(height, _)| *height == one[0].0),
            "{many:?}"
        );
        assert_eq!(one[0].1, 1400 * one[0].0 as usize * 4);
    }

    /// The picture of a layout block, for text that has none.
    fn no_layout(_: &LayoutBlock, _: Alignment) -> Arc<LayoutPicture> {
        unreachable!("the text has no layout block")
    }

    #[test]
    fn layout_spans_borrow_long_unicode_text_and_preedit() {
        let mut document = RichComposeDocument::default();
        document.synchronize(&"é".repeat(512 * 1024), 2, 2);
        let preedit = String::from("世界");
        let attrs = Attrs::new().family(Family::Name(UI_FONT_FAMILY));
        let spans = rich_spans(
            &document,
            2,
            &preedit,
            &attrs,
            test_look(),
            &mut Vec::new(),
            &mut no_layout,
        );

        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].0, "é");
        assert_eq!(spans[0].0.as_ptr(), document.text().as_ptr());
        assert_eq!(spans[1].0, "世界");
        assert_eq!(spans[1].0.as_ptr(), preedit.as_ptr());
        assert_eq!(spans[1].1.text_decoration.underline, UnderlineStyle::Single);
        assert_eq!(spans[2].0.as_ptr(), document.text()[2..].as_ptr());
        assert_eq!(spans[0].0.len() + spans[2].0.len(), 1024 * 1024);
    }

    #[test]
    fn combined_styles_render_without_changing_caret_text_offsets() {
        let mut document = RichComposeDocument::default();
        document.synchronize("first second", 0, 12);
        document.format("bold", "first second", 0, 12);
        document.format("underline", "first second", 0, 12);
        document.format("strike", "first second", 0, 12);
        document.update_selection(12, 12);

        let mut surface = CosmicComposeEditor::default();
        let rendered = surface.render(
            &document,
            document.selection(),
            320.0,
            120.0,
            0.0,
            1.0,
            ComposeEditorStyle {
                text: Color::from_rgb_u8(240, 240, 240),
                link: Color::from_rgb_u8(90, 150, 255),
                selection: Color::from_argb_u8(140, 60, 120, 220),
                selected_text: Color::from_rgb_u8(255, 255, 255),
                misspelling: Color::from_rgb_u8(183, 55, 49),
                fixed_width: false,
                layout_colors: EmailAppearance::default(),
            },
            "",
        );

        assert_eq!(document.text(), "first second");
        assert!(!rendered.tiles.is_empty());
        assert!(rendered.content_height >= LINE_HEIGHT_LOGICAL);
        assert!(rendered.caret_x > 0.0);
        assert!(rendered.caret_y < LINE_HEIGHT_LOGICAL);
        assert!(rendered.caret_y + rendered.caret_height <= rendered.content_height + 1.0);

        let default_attrs = Attrs::new().family(Family::Name(UI_FONT_FAMILY));
        let spans = rich_spans(
            &document,
            document.text().len(),
            "",
            &default_attrs,
            test_look(),
            &mut Vec::new(),
            &mut no_layout,
        );
        assert_eq!(spans[0].1.text_decoration.underline, UnderlineStyle::Single);
        assert!(spans[0].1.text_decoration.strikethrough);
    }

    #[test]
    fn ime_preedit_is_laid_out_at_the_document_cursor() {
        let mut document = RichComposeDocument::default();
        document.synchronize("alpha omega", 6, 6);
        let mut surface = CosmicComposeEditor::default();
        let rendered = surface.render(
            &document,
            document.selection(),
            320.0,
            120.0,
            0.0,
            1.0,
            ComposeEditorStyle {
                text: Color::from_rgb_u8(240, 240, 240),
                link: Color::from_rgb_u8(90, 150, 255),
                selection: Color::from_argb_u8(140, 60, 120, 220),
                selected_text: Color::from_rgb_u8(255, 255, 255),
                misspelling: Color::from_rgb_u8(183, 55, 49),
                fixed_width: false,
                layout_colors: EmailAppearance::default(),
            },
            "世界",
        );

        assert_eq!(surface.paragraphs.text, "alpha 世界omega");
        assert_eq!(
            surface.selection_from_editor(),
            ComposeSelection { start: 6, end: 6 }
        );
        assert!(rendered.caret_x > 0.0);
        assert!(!rendered.tiles.is_empty());
    }

    #[test]
    fn ime_on_either_side_of_a_paragraph_break_preserves_the_document_position() {
        let mut surface = CosmicComposeEditor::default();
        let mut document = RichComposeDocument::default();
        for separator in ["\r\n", "\u{2029}"] {
            let text = format!("Ada{separator}שלום");
            for (line, byte) in [(0, 3), (1, 3 + separator.len())] {
                let selection = document.load(&text, byte as i32, byte as i32);
                assert_eq!(selection.start, if line == 0 { 3 } else { 4 });
                for preedit in ["موعد", "", "漢"] {
                    let rendered = surface.render(
                        &document,
                        selection,
                        360.,
                        160.,
                        0.,
                        1.5,
                        spelling_style(),
                        preedit,
                    );
                    assert_eq!(document.text(), "Ada\nשלום");
                    assert_eq!(surface.editor.cursor().line, line);
                    assert_eq!(surface.selection_from_editor(), selection);
                    assert_eq!(rendered.caret_y > 0., line == 1);
                    surface.editor.with_buffer(|buffer| {
                        assert_eq!(buffer.lines.len(), 2);
                        assert!(buffer.lines[line].text().contains(preedit));
                    });
                }
            }
        }
    }

    #[test]
    fn opposite_paragraphs_share_one_surface_and_select_logical_bytes() {
        let sample = "Ada (موعد) 12:30";
        let text = format!("{sample}\n{sample}");
        let mut document = RichComposeDocument::default();
        document.load(&text, 0, 0);
        let at = (sample.len() + 1) as i32;
        document.format("align:left", &text, 0, text.len() as i32);
        document.format("direction:ltr", &text, 0, 0);
        document.format("direction:rtl", &text, at, at);
        let mut surface = CosmicComposeEditor::default();
        let style = spelling_style();
        let mut selected = document.update_selection(at + 1, at + 1);
        let rendered = surface.render(&document, selected, 400., 160., 0., 1., style, "");
        assert!(rendered.caret_y > 0.);
        assert!(
            line_extents(&surface)
                .iter()
                .all(|(start, _)| start.abs() < 1.)
        );
        surface.editor.with_buffer(|buffer| {
            assert_eq!(
                buffer.layout_runs().map(|r| r.rtl).collect::<Vec<_>>(),
                [false, true]
            );
        });
        for (shift, key, expected) in [
            (true, "\u{f703}", (at + 1, at + 2)),
            (true, "\u{f703}", (at + 1, at + 3)),
            (false, "\u{f702}", (at + 1, at + 1)),
        ] {
            let next = surface
                .handle_navigation(
                    &document, selected, 400., 1., style, "", key, false, shift, false, false,
                )
                .unwrap();
            assert_eq!((next.start, next.end), expected);
            selected = document.update_selection(next.start, next.end);
            surface.render(&document, selected, 400., 160., 0., 1., style, "");
        }
        assert_eq!(document.text(), text);
    }

    #[test]
    fn line_breaks_render_at_every_caret_position() {
        let style = ComposeEditorStyle {
            text: Color::from_rgb_u8(240, 240, 240),
            link: Color::from_rgb_u8(90, 150, 255),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(183, 55, 49),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        };

        for text in ["\n", "first\n", "\nsecond", "first\nsecond"] {
            for offset in 0..=text.len() {
                if !text.is_char_boundary(offset) {
                    continue;
                }
                let mut document = RichComposeDocument::default();
                document.synchronize(text, offset as i32, offset as i32);
                let mut surface = CosmicComposeEditor::default();
                let rendered = surface.render(
                    &document,
                    document.selection(),
                    320.0,
                    120.0,
                    0.0,
                    1.0,
                    style,
                    "",
                );

                assert!(
                    rendered.content_height >= LINE_HEIGHT_LOGICAL,
                    "failed to lay out {text:?} at byte offset {offset}",
                );
                assert!(
                    !rendered.tiles.is_empty(),
                    "failed to render {text:?} at byte offset {offset}",
                );
                assert_eq!(
                    surface.selection_from_editor(),
                    ComposeSelection {
                        start: offset as i32,
                        end: offset as i32,
                    },
                    "caret mapping changed for {text:?} at byte offset {offset}",
                );
            }
        }
    }

    #[test]
    fn the_trailing_empty_paragraph_has_no_hidden_text() {
        let mut document = RichComposeDocument::default();
        document.synchronize("message\n", 8, 8);
        let mut surface = CosmicComposeEditor::default();
        surface.render(
            &document,
            document.selection(),
            320.0,
            120.0,
            0.0,
            1.0,
            ComposeEditorStyle {
                text: Color::from_rgb_u8(240, 240, 240),
                link: Color::from_rgb_u8(90, 150, 255),
                selection: Color::from_argb_u8(140, 60, 120, 220),
                selected_text: Color::from_rgb_u8(255, 255, 255),
                misspelling: Color::from_rgb_u8(183, 55, 49),
                fixed_width: false,
                layout_colors: EmailAppearance::default(),
            },
            "",
        );

        surface
            .editor
            .with_buffer(|buffer| assert_eq!(buffer.lines.last().unwrap().text(), ""));
        assert_eq!(document.text(), "message\n");
        assert_eq!(surface.paragraphs.text, document.text());
        assert_eq!(
            surface.selection_from_editor(),
            ComposeSelection { start: 8, end: 8 },
        );
    }

    #[test]
    fn rich_lines_match_cosmic_texts_own_paragraphs() {
        let mut font_system = FontSystem::new();
        let base = Attrs::new().family(Family::Name(UI_FONT_FAMILY));
        let bold = base.clone().weight(Weight::BOLD);
        let link = base.clone().color(CosmicColor::rgb(0, 90, 180));
        let cases: Vec<Vec<(&str, Attrs<'static>)>> = vec![
            vec![],
            vec![("plain", base.clone())],
            vec![("first\n\nthird", base.clone())],
            vec![
                ("Hello ", base.clone()),
                ("bold\nnext", bold.clone()),
                (" line", base.clone()),
            ],
            vec![
                ("שלום ", base.clone()),
                ("مرحبا\n", link.clone()),
                ("世界 👩‍💻", bold.clone()),
            ],
            vec![("a\nb\u{2029}c", base.clone())],
        ];
        for spans in cases {
            let mut expected = Buffer::new(&mut font_system, Metrics::new(13.0, 18.0));
            expected.set_rich_text(
                spans.iter().map(|(text, attrs)| (*text, attrs.clone())),
                &base,
                cosmic_text::Shaping::Advanced,
                None,
            );
            let mut actual = Buffer::new(&mut font_system, Metrics::new(13.0, 18.0));
            let style = |_| paragraph::ParagraphStyle::default();
            let lines = Paragraphs::default().lines(&spans, &base, 0..0, style, |_| false);
            replace_changed_lines(&mut actual, lines);
            assert_eq!(actual.lines.len(), expected.lines.len(), "{spans:?}");
            for (line, reference) in actual.lines.iter().zip(&expected.lines) {
                assert_eq!(line.text(), reference.text());
                assert_eq!(line.attrs_list(), reference.attrs_list());
                assert_eq!(line.align(), reference.align());
            }
        }
    }

    #[test]
    fn edits_render_like_a_fresh_layout() {
        let style = ComposeEditorStyle {
            text: Color::from_rgb_u8(30, 30, 30),
            link: Color::from_rgb_u8(0, 90, 180),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(183, 55, 49),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        };
        let quote = (0..40)
            .map(|line| format!("> Row {line}: café العربية 👩‍💻 quoted text that wraps\n"))
            .collect::<String>();
        let mut document = RichComposeDocument::default();
        document.load(&format!("\n\n{quote}"), 0, 0);
        let mut surface = CosmicComposeEditor::default();
        let mut text = document.text().to_owned();
        let edits: [&dyn Fn(&str) -> String; 6] = [
            &|text| format!("Thanks{text}"),
            &|text| text.replacen("Thanks", "Thanks\nfor this", 1),
            &|text| text.replacen("Thanks\nfor", "Thanks for", 1),
            &|text| text.replacen("Row 3", "Row three", 1),
            &|text| text.replacen("> Row 7", "", 1),
            &|text| text.replacen("Row 9:", "Row 9:\npasted\nlines", 1),
        ];
        for (step, edit) in edits.into_iter().enumerate() {
            text = edit(&text);
            let end = text.len() as i32;
            document.synchronize(&text, end, end);
            if step == 3 {
                document.format("bold", &text, 0, 10);
            }
            for scale in [1.0, 2.0] {
                let actual = surface.render(
                    &document,
                    document.selection(),
                    320.0,
                    600.0,
                    0.0,
                    scale,
                    style,
                    "",
                );
                let expected = CosmicComposeEditor::default().render(
                    &document,
                    document.selection(),
                    320.0,
                    600.0,
                    0.0,
                    scale,
                    style,
                    "",
                );
                assert_eq!(
                    actual.content_height, expected.content_height,
                    "step {step}"
                );
                assert_eq!(
                    (actual.caret_x, actual.caret_y, actual.caret_height),
                    (expected.caret_x, expected.caret_y, expected.caret_height),
                    "step {step}"
                );
                assert_eq!(actual.tiles.len(), expected.tiles.len(), "step {step}");
                for (actual, expected) in actual.tiles.iter().zip(&expected.tiles) {
                    assert_eq!(
                        actual.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                        expected.image.to_rgba8_premultiplied().unwrap().as_bytes(),
                        "step {step} scale {scale} tile {}",
                        actual.y
                    );
                }
            }
        }
    }

    #[test]
    fn text_ending_in_a_wide_character_lays_out_with_the_caret_elsewhere() {
        let mut ending_in_a_picture = RichComposeDocument::default();
        ending_in_a_picture.load("Logo\n", 5, 5);
        ending_in_a_picture.insert_image(InlineImage::from_file_bytes(red_png(8, 8), "").unwrap());
        let mut documents = ["Café", "Thanks 👋"].map(|text| {
            let mut document = RichComposeDocument::default();
            document.load(text, 0, 0);
            document
        });
        for document in documents.iter_mut().chain([&mut ending_in_a_picture]) {
            document.update_selection(0, 0);
            let mut surface = CosmicComposeEditor::default();
            let rendered = surface.render(
                document,
                document.selection(),
                320.0,
                120.0,
                0.0,
                1.0,
                spelling_style(),
                "",
            );
            assert!(rendered.content_height > 0.0, "{:?}", document.text());
        }
    }

    fn spelling_style() -> ComposeEditorStyle {
        ComposeEditorStyle {
            text: Color::from_rgb_u8(30, 30, 30),
            link: Color::from_rgb_u8(0, 90, 180),
            selection: Color::from_argb_u8(140, 60, 120, 220),
            selected_text: Color::from_rgb_u8(255, 255, 255),
            misspelling: Color::from_rgb_u8(255, 0, 0),
            fixed_width: false,
            layout_colors: EmailAppearance::default(),
        }
    }

    fn underlined(editor: &mut CosmicComposeEditor, document: &RichComposeDocument) -> Vec<String> {
        editor.render(
            document,
            document.selection(),
            320.0,
            120.0,
            0.0,
            1.0,
            spelling_style(),
            "",
        );
        editor
            .squiggles
            .iter()
            .map(|squiggle| document.text()[squiggle.start..squiggle.end].to_owned())
            .collect()
    }

    #[test]
    fn underlines_follow_edits_and_leave_words_edits_change() {
        let mut document = RichComposeDocument::default();
        document.load("Teh cat sat on teh mat", 22, 22);
        let mut editor = CosmicComposeEditor::default();
        let found_at = document.revision();
        editor.set_misspellings(&document, found_at, vec![0..3, 15..18]);
        assert_eq!(underlined(&mut editor, &document), ["Teh", "teh"]);

        // Typing at the start moves both lines along.
        document.synchronize_key_edit("So Teh cat sat on teh mat", 3, 3, "");
        assert_eq!(underlined(&mut editor, &document), ["Teh", "teh"]);
        assert_eq!(editor.squiggles[0].start, 3);

        // Correcting a word takes its line away; the other stays.
        document.synchronize_key_edit("So Teh cat sat on the mat", 21, 21, "");
        assert_eq!(underlined(&mut editor, &document), ["Teh"]);

        // A letter typed onto the word makes it another word.
        document.synchronize_key_edit("So Tehx cat sat on the mat", 7, 7, "x");
        assert!(underlined(&mut editor, &document).is_empty());

        // Undo brings the text back, but not the line: it waits for the next check.
        document.history("undo");
        assert!(underlined(&mut editor, &document).is_empty());

        // A check that started before these edits still lands on the right word.
        editor.set_misspellings(&document, found_at, vec![0..3, 15..18]);
        assert_eq!(underlined(&mut editor, &document), ["Teh"]);
    }

    #[test]
    fn the_word_being_typed_is_underlined_once_the_caret_leaves_it() {
        let mut document = RichComposeDocument::default();
        document.load("Thanks, recieve", 15, 15);
        let mut editor = CosmicComposeEditor::default();
        let recieve = 8..15;
        editor.set_misspellings(&document, document.revision(), vec![recieve.clone()]);
        assert!(underlined(&mut editor, &document).is_empty());

        // Typing a space finishes the word.
        document.synchronize_key_edit("Thanks, recieve ", 16, 16, " ");
        assert_eq!(underlined(&mut editor, &document), ["recieve"]);

        // A word already underlined stays so when a later check finds it again with the caret
        // in it.
        document.update_selection(10, 10);
        editor.set_misspellings(&document, document.revision(), vec![recieve]);
        assert_eq!(underlined(&mut editor, &document), ["recieve"]);
    }

    #[test]
    fn the_underlined_word_under_the_pointer_is_found_and_accepted_words_go() {
        let mut document = RichComposeDocument::default();
        document.load("Teh cat sat on teh mat", 22, 22);
        let mut editor = CosmicComposeEditor::default();
        editor.set_misspellings(&document, document.revision(), vec![0..3, 15..18]);
        underlined(&mut editor, &document);
        let first = editor.squiggles[0];
        let middle_y = (first.top + first.bottom) / 2.0;
        assert_eq!(
            editor.misspelling_at((first.left + first.right) / 2.0, middle_y, 1.0),
            Some(0..3)
        );
        assert_eq!(
            editor.misspelling_at(first.right + 12.0, middle_y, 1.0),
            None
        );
        assert_eq!(
            editor.misspelling_at(first.left + 1.0, first.bottom + 30.0, 1.0),
            None
        );
        // A tapped word's menu opens below its line, in logical pixels at any scale.
        let middle_x = (first.left + first.right) / 2.0;
        assert_eq!(
            editor.misspelling_line_bottom(middle_x, middle_y, 1.0),
            Some(first.bottom)
        );
        assert_eq!(
            editor.misspelling_line_bottom(middle_x / 2.0, middle_y / 2.0, 2.0),
            Some(first.bottom / 2.0)
        );

        editor.accept_word(&document, "teh");
        assert_eq!(underlined(&mut editor, &document), ["Teh"]);
    }

    #[test]
    fn whole_words_are_told_from_parts_of_words() {
        let text = "Teh. teh.s teh's x-teh";
        assert!(is_whole_word(text, &(0..3)));
        assert!(!is_whole_word(text, &(5..8)));
        assert!(!is_whole_word(text, &(11..14)));
        assert!(is_whole_word(text, &(19..22)));
        assert!(!is_whole_word(text, &(0..2)));
        assert!(!is_whole_word(text, &(20..30)));
        let accented = "très bien";
        assert!(is_whole_word(accented, &(0..5)));
        assert!(!is_whole_word(accented, &(0..3)));
    }

    /// Lays `document` out `width` logical pixels wide at `scale` and returns the pixels, one
    /// row after another, `width * scale` pixels to a row.
    fn painted(
        editor: &mut CosmicComposeEditor,
        document: &RichComposeDocument,
        width: f32,
        scale: f32,
        style: ComposeEditorStyle,
    ) -> Vec<[u8; 4]> {
        let rendered = editor.render(
            document,
            document.selection(),
            width,
            200.0,
            0.0,
            scale,
            style,
            "",
        );
        picture(&rendered).as_chunks::<4>().0.to_vec()
    }

    /// Where each visual line's glyphs start and end.
    fn line_extents(editor: &CosmicComposeEditor) -> Vec<(f32, f32)> {
        editor.editor.with_buffer(|buffer| {
            buffer
                .layout_runs()
                .map(|run| {
                    // Glyph order follows the paragraph's direction.
                    run.glyphs
                        .iter()
                        .fold((f32::MAX, f32::MIN), |(left, right), glyph| {
                            (left.min(glyph.x), right.max(glyph.x + glyph.w))
                        })
                })
                .collect()
        })
    }

    #[test]
    fn highlights_paint_behind_their_words_only() {
        let mut document = RichComposeDocument::default();
        document.load("plain marked plain", 0, 0);
        let text = document.text().to_owned();
        let marked = text.find("marked").unwrap();
        let marked_end = marked + "marked".len();
        document.format("highlight:#ffeb3b", &text, marked as i32, marked_end as i32);
        document.update_selection(0, 0);
        // On a dark theme the text on a light highlight turns dark to stay readable.
        let dark = ComposeEditorStyle {
            text: Color::from_rgb_u8(230, 230, 230),
            ..spelling_style()
        };
        for (style, scale) in [(spelling_style(), 1.0), (dark, 2.0)] {
            let mut editor = CosmicComposeEditor::default();
            let pixels = painted(&mut editor, &document, 320.0, scale, style);
            let width = (320.0 * scale) as usize;
            let (left, right) = (editor.glyph_left(marked), editor.glyph_left(marked_end));
            let highlighted: Vec<usize> = pixels
                .iter()
                .enumerate()
                .filter(|(_, pixel)| **pixel == [0xff, 0xeb, 0x3b, 0xff])
                .map(|(index, _)| index % width)
                .collect();
            assert!(!highlighted.is_empty());
            for x in highlighted {
                assert!(
                    x as f32 >= left.floor() && x as f32 <= right.ceil(),
                    "highlight at {x} outside {left}..{right}"
                );
            }
            assert!(
                pixels.contains(&[0x20, 0x21, 0x24, 0xff]),
                "no dark text on the highlight"
            );
        }
    }

    #[test]
    fn bold_italic_underline_and_strike_show_on_their_text() {
        // The UI font has no bold or italic face of its own. Bold comes from its weight axis,
        // and cosmic-text slants it for italic.
        let paint = |kind: Option<&str>| {
            let mut document = RichComposeDocument::default();
            document.load("Illinois", 0, 0);
            if let Some(kind) = kind {
                let text = document.text().to_owned();
                document.format(kind, &text, 0, text.len() as i32);
            }
            document.update_selection(0, 0);
            let mut editor = CosmicComposeEditor::default();
            painted(&mut editor, &document, 320.0, 4.0, spelling_style())
        };
        let width = 320 * 4;
        let rows = |pixels: &[[u8; 4]]| -> Vec<(usize, usize)> {
            // Each row with ink, and where its ink starts.
            pixels
                .chunks(width)
                .enumerate()
                .filter_map(|(y, row)| row.iter().position(|pixel| pixel[3] > 128).map(|x| (y, x)))
                .collect()
        };
        let ink = |pixels: &[[u8; 4]]| pixels.iter().filter(|pixel| pixel[3] > 128).count();
        let plain = paint(None);
        let plain_rows = rows(&plain);
        let plain_bottom = plain_rows.last().unwrap().0;

        let bold = paint(Some("bold"));
        assert!(ink(&bold) > ink(&plain) * 6 / 5, "bold adds no weight");

        let italic = rows(&paint(Some("italic")));
        let quarter = italic.len() / 4;
        let (top, bottom) = (italic[quarter].1, italic[italic.len() - 1 - quarter].1);
        assert!(
            top > bottom + 2,
            "italic doesn't lean forward, its left edge is at {top} near the top and {bottom} near the bottom"
        );

        let underline = paint(Some("underline"));
        assert!(
            rows(&underline).iter().any(|(y, _)| *y > plain_bottom),
            "no underline below the text"
        );
        assert!(
            ink(&paint(Some("strike"))) > ink(&plain),
            "no strikethrough"
        );
    }

    #[test]
    fn paragraphs_line_up_as_the_document_says() {
        let mut document = RichComposeDocument::default();
        document.load("left\ncenter\nright\n", 0, 0);
        let mut editor = CosmicComposeEditor::default();
        painted(&mut editor, &document, 320.0, 1.0, spelling_style());
        let text = document.text().to_owned();
        let center = text.find("center").unwrap() as i32;
        let right = text.find("right").unwrap() as i32;
        document.format("align:center", &text, center, center);
        document.format("align:right", &text, right, right);
        let end = text.len() as i32;
        document.update_selection(end, end);
        let pixels = painted(&mut editor, &document, 320.0, 1.0, spelling_style());

        let lines = line_extents(&editor);
        assert!(lines[0].0 < 1.0, "{lines:?}");
        assert!(
            (lines[1].0 - (320.0 - lines[1].1)).abs() <= 1.0,
            "{lines:?}"
        );
        assert!(lines[2].1 > 319.0, "{lines:?}");
        // The empty line after them goes on as the paragraph above it.
        let rendered = editor.render(
            &document,
            document.selection(),
            320.0,
            200.0,
            0.0,
            1.0,
            spelling_style(),
            "",
        );
        assert!(rendered.caret_x > 310.0, "caret at {}", rendered.caret_x);

        // Lines kept from the layout before match a fresh one.
        assert_eq!(
            pixels,
            painted(
                &mut CosmicComposeEditor::default(),
                &document,
                320.0,
                1.0,
                spelling_style()
            )
        );

        // Once formatted, the empty paragraph keeps its alignment across caret moves.
        document.format("align:center", &text, end, end);
        let caret_x = |editor: &mut CosmicComposeEditor, document: &RichComposeDocument| {
            editor
                .render(
                    document,
                    document.selection(),
                    320.0,
                    200.0,
                    0.0,
                    1.0,
                    spelling_style(),
                    "",
                )
                .caret_x
        };
        assert!((caret_x(&mut editor, &document) - 160.0).abs() <= 1.0);
        document.update_selection(0, 0);
        caret_x(&mut editor, &document);
        document.update_selection(end, end);
        assert!((caret_x(&mut editor, &document) - 160.0).abs() <= 1.0);
    }

    #[test]
    fn the_caret_on_an_empty_line_sits_where_typing_goes() {
        let caret_x = |document: &RichComposeDocument| {
            CosmicComposeEditor::default()
                .render(
                    document,
                    document.selection(),
                    320.0,
                    200.0,
                    0.0,
                    1.0,
                    spelling_style(),
                    "",
                )
                .caret_x
        };
        let mut document = RichComposeDocument::default();
        document.format("align:right", "", 0, 0);
        assert_eq!(caret_x(&document), 320.0);

        let mut document = RichComposeDocument::default();
        document.load("first\n\nlast", 0, 0);
        let text = document.text().to_owned();
        document.format("align:center", &text, 0, text.len() as i32);
        document.update_selection(6, 6);
        assert_eq!(caret_x(&document), 160.0);
    }

    #[test]
    fn bigger_text_makes_its_line_taller() {
        let mut document = RichComposeDocument::default();
        document.load("normal\nhuge", 0, 0);
        let text = document.text().to_owned();
        let huge = text.find("huge").unwrap() as i32;
        let mut editor = CosmicComposeEditor::default();
        let render = |editor: &mut CosmicComposeEditor, document: &RichComposeDocument| {
            editor.render(
                document,
                document.selection(),
                320.0,
                200.0,
                0.0,
                1.0,
                spelling_style(),
                "",
            )
        };
        let before = render(&mut editor, &document).content_height;
        document.format("size:huge", &text, huge, text.len() as i32);
        let end = text.len() as i32;
        document.update_selection(end, end);
        let after = render(&mut editor, &document);
        assert_eq!(after.content_height, before + LINE_HEIGHT_LOGICAL);
        assert_eq!(after.caret_height, LINE_HEIGHT_LOGICAL * 2.0);
        assert_eq!(after.caret_y, LINE_HEIGHT_LOGICAL);
    }

    /// Where the caret at `offset` starts and how high it is, and its line's top, height and
    /// baseline.
    fn caret_and_line(document: &mut RichComposeDocument, offset: usize) -> ([f32; 2], [f32; 3]) {
        document.update_selection(offset as i32, offset as i32);
        let mut editor = CosmicComposeEditor::default();
        let shown = editor.render(
            document,
            document.selection(),
            320.0,
            200.0,
            0.0,
            1.0,
            spelling_style(),
            "",
        );
        let line = editor.editor.with_buffer(|buffer| {
            let run = buffer
                .layout_runs()
                .find(|run| {
                    run.line_top <= shown.caret_y && shown.caret_y < run.line_top + run.line_height
                })
                .unwrap();
            [run.line_top, run.line_height, run.line_y]
        });
        ([shown.caret_y, shown.caret_height], line)
    }

    #[test]
    fn the_caret_beside_a_tall_picture_is_where_the_letters_are() {
        let mut plain = RichComposeDocument::default();
        plain.load("ab", 0, 0);
        let ([top, height], [line_top, line_height, baseline]) = caret_and_line(&mut plain, 1);
        assert_eq!([top, height], [line_top, line_height]);
        let above_baseline = baseline - top;

        // Before the picture, after it, and in a line that starts with it.
        for (text, at) in [("ab", 1), ("ab", 2), ("ab", 0), ("", 0)] {
            let mut document = RichComposeDocument::default();
            document.load(text, at, at);
            document.insert_image(InlineImage::from_file_bytes(red_png(40, 600), "").unwrap());
            for offset in 0..=document.text().len() {
                if !document.text().is_char_boundary(offset) {
                    continue;
                }
                let ([top, height], [line_top, line_height, baseline]) =
                    caret_and_line(&mut document, offset);
                assert_eq!(line_height, 600.0);
                assert_eq!(height, LINE_HEIGHT_LOGICAL, "{text:?}, {at}, {offset}");
                assert!(
                    (baseline - top - above_baseline).abs() < 0.1,
                    "{text:?}, {at}, {offset}: {top} for a baseline at {baseline}"
                );
                assert!(top > line_top + 200.0);
            }
        }
    }

    /// Android's handles hang from the caret, and take what is under them by its place from it.
    #[test]
    fn the_ends_of_a_selection_beside_a_tall_picture_are_where_the_letters_are() {
        let mut document = RichComposeDocument::default();
        document.load("ab", 2, 2);
        document.insert_image(InlineImage::from_file_bytes(red_png(40, 600), "").unwrap());
        let ([caret_top, _], _) = caret_and_line(&mut document, 1);
        let mut editor = CosmicComposeEditor::default();
        for (anchor, cursor) in [(1, 1), (0, 1), (1, 0)] {
            document.update_selection(anchor, cursor);
            painted(&mut editor, &document, 320.0, 1.0, spelling_style());
            let (_, y, _) = editor.caret_geometry(1.0);
            assert_eq!(y, caret_top);
            let (cursor, anchor) = editor.cursor_and_anchor().unwrap();
            for end in [cursor, anchor] {
                assert_eq!([end.min_y(), end.height()], [0.0, LINE_HEIGHT_LOGICAL]);
            }
            let letter = LogicalPoint::new(-1.0, LINE_HEIGHT_LOGICAL / 2.0);
            assert!(editor.offset_at(letter).is_some_and(|offset| offset < 2));
        }
    }

    #[test]
    fn the_caret_is_as_high_as_the_letters_it_stands_in() {
        let mut document = RichComposeDocument::default();
        document.load("small huge", 0, 0);
        document.format("size:huge", "small huge", 6, 10);
        let ([small_top, small], [line_top, line, baseline]) = caret_and_line(&mut document, 3);
        let ([huge_top, huge], _) = caret_and_line(&mut document, 8);
        assert_eq!([huge_top, huge], [line_top, line]);
        assert_eq!(small, LINE_HEIGHT_LOGICAL);
        assert!(huge > small);
        // Around the small letters, on the baseline of both.
        assert!(small_top > line_top && small_top + small < line_top + line);
        assert!(small_top < baseline && baseline < small_top + small);
        // What's typed between the two follows the text before it.
        assert_eq!(caret_and_line(&mut document, 6).0, [small_top, small]);
    }

    #[test]
    fn up_and_down_leave_a_line_with_a_tall_picture() {
        let mut document = RichComposeDocument::default();
        document.load("above\nbeside\nbelow", 12, 12);
        document.insert_image(InlineImage::from_file_bytes(red_png(40, 600), "").unwrap());
        for (key, line) in [(Motion::Up, 0), (Motion::Down, 2)] {
            document.update_selection(8, 8);
            let mut editor = CosmicComposeEditor::default();
            editor.render(
                &document,
                document.selection(),
                320.0,
                200.0,
                0.0,
                1.0,
                spelling_style(),
                "",
            );
            editor
                .paragraphs
                .navigate(&mut editor.editor, &mut editor.font_system, key);
            assert_eq!(editor.editor.cursor().line, line);
        }
    }

    /// The style a character gets from the toolbar's `commands`.
    fn style_from(commands: &[&str]) -> CharacterStyle {
        let mut document = RichComposeDocument::default();
        document.load("x", 0, 0);
        for command in commands {
            document.format(command, "x", 0, 1);
        }
        document.style_runs()[0].style.clone()
    }

    #[test]
    fn character_styles_become_text_attributes() {
        let base = Attrs::new().family(Family::Name(UI_FONT_FAMILY));
        let look = test_look();
        let styled = style_from(&["color:#1a73e8", "size:small", "family:serif"]);
        let attrs = character_attrs(&base, &styled, look);
        assert_eq!(attrs.color_opt, Some(CosmicColor::rgb(0x1a, 0x73, 0xe8)));
        assert_eq!(attrs.family, Family::Serif);
        assert_eq!(
            attrs.metrics_opt.map(Metrics::from),
            Some(Metrics::new(
                FONT_SIZE_LOGICAL * 13.0 / 16.0,
                LINE_HEIGHT_LOGICAL * 13.0 / 16.0
            ))
        );
        assert_eq!(attrs.metadata, 0);

        // Normal text keeps the editor's own size, family and color.
        let unstyled = CharacterStyle::default();
        let plain = character_attrs(&base, &unstyled, look);
        assert_eq!(plain, base);

        // Code stays monospace whatever the family.
        let code = style_from(&["family:serif", "code"]);
        assert_eq!(
            character_attrs(&base, &code, look).family,
            Family::Monospace
        );

        // An installed font is asked for by name.
        let named = style_from(&["family:Comic Sans MS"]);
        assert_eq!(
            character_attrs(&base, &named, look).family,
            Family::Name("Comic Sans MS")
        );

        // A highlight marks the glyphs with its color, and the text on it reads either way.
        let highlighted = style_from(&["highlight:#0b5394"]);
        let attrs = character_attrs(&base, &highlighted, look);
        assert_eq!(attrs.metadata, HIGHLIGHTED | 0x0b_53_94);
        assert_eq!(attrs.color_opt, Some(CosmicColor::rgb(0xff, 0xff, 0xff)));
    }

    #[test]
    fn serif_and_monospace_text_use_installed_fonts() {
        let editor = CosmicComposeEditor::default();
        let db = editor.font_system.db();
        for family in [Family::Serif, Family::Monospace] {
            let query = cosmic_text::fontdb::Query {
                families: &[family],
                ..Default::default()
            };
            assert!(
                db.query(&query).is_some(),
                "no font for {}",
                db.family_name(&family)
            );
        }
    }

    /// Where the layout's image is: its left and its width, in physical pixels.
    fn image_box(editor: &CosmicComposeEditor) -> (f32, f32) {
        editor.editor.with_buffer(|buffer| {
            buffer
                .layout_runs()
                .flat_map(|run| run.glyphs.iter())
                .find(|glyph| glyph.metadata & OBJECT != 0)
                .map(|glyph| (glyph.x, glyph.w))
                .expect("an image in the layout")
        })
    }

    /// A PNG `width` by `height` in pure red.
    fn red_png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            width,
            height,
            image::Rgba([255, 0, 0, 255]),
        ))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
        bytes
    }

    #[test]
    fn images_take_their_room_in_the_text_and_show_there() {
        let mut document = RichComposeDocument::default();
        document.load("ab", 1, 1);
        document.insert_image(InlineImage::from_file_bytes(red_png(40, 30), "").unwrap());
        assert_eq!(document.text(), "a\u{fffc}b");
        let mut editor = CosmicComposeEditor::default();
        let pixels = painted(&mut editor, &document, 320.0, 2.0, spelling_style());
        let width = 640;
        // The image's room: 40 by 30 points, at twice the pixels.
        let (left, image_width) = image_box(&editor);
        assert_eq!(image_width, 80.0);
        assert_eq!(editor.glyph_left(4), left + image_width);
        let rendered = editor.render(
            &document,
            document.selection(),
            320.0,
            200.0,
            0.0,
            2.0,
            spelling_style(),
            "",
        );
        assert_eq!(rendered.content_height, 30.0);
        let red: Vec<(usize, usize)> = pixels
            .iter()
            .enumerate()
            .filter(|(_, pixel)| **pixel == [255, 0, 0, 255])
            .map(|(index, _)| (index % width, index / width))
            .collect();
        assert_eq!(red.len(), 80 * 60);
        let columns = left.floor() as usize..=(left + image_width).ceil() as usize;
        assert!(red.iter().all(|(x, y)| columns.contains(x) && *y < 60));

        // A click on it selects it.
        let selection = editor
            .handle_pointer(
                &document,
                document.selection(),
                320.0,
                2.0,
                spelling_style(),
                "",
                (left / 2.0) + 10.0,
                10.0,
                "down",
                false,
                false,
                Duration::ZERO,
            )
            .unwrap();
        assert_eq!(selection, ComposeSelection { start: 1, end: 4 });
    }

    #[test]
    fn images_wider_than_the_text_shrink_to_fit() {
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document.insert_image(InlineImage::from_file_bytes(red_png(800, 400), "").unwrap());
        let mut editor = CosmicComposeEditor::default();
        let rendered = editor.render(
            &document,
            document.selection(),
            320.0,
            400.0,
            0.0,
            1.0,
            spelling_style(),
            "",
        );
        assert_eq!(rendered.content_height, 160.0);
        assert_eq!(image_box(&editor).1, 320.0);
    }

    #[test]
    fn photos_show_read_at_their_size_and_keep_only_that_size() {
        // A photo far larger than it shows: red above, blue below.
        let picture = image::RgbImage::from_fn(1600, 1200, |_, y| {
            image::Rgb(if y < 600 { [255, 0, 0] } else { [0, 0, 255] })
        });
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(picture)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let mut document = RichComposeDocument::default();
        document.load("", 0, 0);
        document.insert_image(InlineImage::from_file_bytes(jpeg, "").unwrap());
        let mut editor = CosmicComposeEditor::default();
        let pixels = painted(&mut editor, &document, 200.0, 1.0, spelling_style());
        let (left, width) = image_box(&editor);
        assert_eq!(width, 200.0);
        let middle = (left + width / 2.0) as usize;
        let at = |y: usize| pixels[y * 200 + middle];
        assert!(at(20)[0] > 200 && at(20)[2] < 60, "{:?}", at(20));
        assert!(at(130)[2] > 200 && at(130)[0] < 60, "{:?}", at(130));
        // As the window narrows, only the size it shows at now is kept.
        painted(&mut editor, &document, 150.0, 1.0, spelling_style());
        painted(&mut editor, &document, 120.0, 1.0, spelling_style());
        let sizes: Vec<_> = editor
            .image_pixels
            .keys()
            .map(|(_, w, h)| (*w, *h))
            .collect();
        assert_eq!(sizes, [(120, 90)]);
    }

    #[test]
    fn dark_colors_lighten_on_a_dark_theme_only() {
        let navy = 0x0b_1f_4d;
        assert_eq!(shown_color(navy, false), navy);
        let shown = shown_color(navy, true);
        assert!(rgb_luminance(shown) > rgb_luminance(navy));
        // Colors that already read on a dark background stay as chosen.
        assert_eq!(shown_color(0xff_eb_3b, true), 0xff_eb_3b);
        assert_eq!(text_on(0xff_eb_3b), 0x20_21_24);
        assert_eq!(text_on(0x0b_53_94), 0xff_ff_ff);
    }
}
