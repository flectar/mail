#[cfg(test)]
mod appearance_tests;
mod cpu_scene;
mod details;
#[cfg(test)]
mod details_tests;
mod embedded;
mod emoji_pictures;
mod interaction;
mod layout_block;
pub(crate) mod lines;
#[cfg(test)]
mod lines_tests;
mod quotes;
mod reading_place;
#[cfg(test)]
mod regression;
mod semantics;
mod text;
mod without_alpha;
use crate::email_document::ScannedHtml;
use crate::message_appearance::{AppearanceDocument, EmailAppearance};
#[cfg(test)]
use anyrender::render_to_buffer;
use anyrender::{ImageRenderer, PaintScene};
use blitz_dom::{
    BaseDocument, Document, DocumentConfig, Point as DomPoint, UserAgentStylesheet, local_name,
};
use blitz_html::HtmlDocument;
#[cfg(test)]
use blitz_paint::paint_scene;
use blitz_paint::{PaintCache, paint_scene_cached};
use blitz_traits::net::NetWaker;
use blitz_traits::{SmolStr, net::NetProvider, node_id::NodeId, shell::Viewport};
use details::FindMatch;
pub(crate) use details::set_default_summary;
pub(crate) use embedded::{HEADER_VALUE, HeaderLines, set_header_lines};
use i_slint_core::input::PressTime;
use keyboard_types::{Key, NamedKey};
pub(crate) use layout_block::{LayoutPicture, paint_layout_block};
use parley::layout::PositionedLayoutItem;
pub(crate) use quotes::{
    Repeated, forget_messages as forget_opened_quotes, is_opened as quote_is_opened,
    set_name as set_quote_name, set_opened as set_quote_opened, shows_alike,
};
use reading_place::ReadingPlace;
use semantics::*;
#[cfg(feature = "gpu-renderer")]
use slint::wgpu_30::wgpu;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(feature = "gpu-renderer")]
use anyrender_vello::VelloScenePainter;
use anyrender_vello_cpu::{ImageCacheConfig, VelloCpuImageRenderer};
#[cfg(feature = "gpu-renderer")]
use std::num::NonZeroUsize;

const INITIAL_WIDTH: u32 = 520;
const INITIAL_HEIGHT: u32 = 900;
const MIN_EMAIL_SURFACE_HEIGHT: f32 = 64.0;
const EMAIL_SURFACE_BOTTOM_PAD: f32 = 12.0;
/// Email bodies are painted in tiles this many device pixels tall. On the CPU
/// they are as tall as Chromium's software tiles, so the tiles a view cuts
/// through, and the one kept beyond each of its edges, hold little that isn't
/// on screen. One tile beyond the edges is what WebKit keeps around a view at
/// rest. The GPU's tiles are taller, as each is a pass of its own there.
const CPU_TILE_ROWS: u32 = 256;
#[cfg(feature = "gpu-renderer")]
const GPU_TILE_ROWS: u32 = 512;
const EMAIL_TILE_OVERSCAN: u32 = 1;
/// How many neighbouring tiles the CPU paints in one pass, which costs less
/// than a pass for each.
const CPU_TILES_PER_PASS: u32 = 2;
/// How long a step of painting may keep a scroll waiting before the rest of
/// what it brought into view is left for the next step.
const SCROLL_STEP_BUDGET: Duration = Duration::from_millis(8);
const MAX_EMAIL_SURFACE_HEIGHT: f32 = 100_000.0;
const LIMITED_SURFACE: &str =
    "Large message surface limited. Reader or plain text view contains the complete text.";
const MIN_EMAIL_ZOOM: f32 = 0.5;
// Building a Vello scene for highly fragmented email markup can exhaust or
// reset some graphics drivers before wgpu can return a recoverable error.
// The software renderer uses the same bounded tile cache without submitting
// that scene to the GPU. This is a content-complexity budget, not a sender or
// template allow/deny list.
#[cfg(any(feature = "gpu-renderer", test))]
const MAX_GPU_EMAIL_NODES: usize = 4_096;

// Keep long prose, URLs and code identifiers inside the reading viewport.
// `break-word` only breaks a word when the actual line needs it; unlike
// `anywhere`, it preserves the word's intrinsic width while an email table
// chooses its columns. Authored fixed-width designs can still use auto-fit.
const EMAIL_USER_AGENT_STYLE: &str = r#"
  a:any-link { color: #0969da; cursor: pointer; }
  html, body { overflow-wrap: break-word; word-break: normal; }
  /* A message shows whole and nothing in it scrolls by itself. With the root's
     overflow visible, the body's applies to the view instead of cutting the
     message off after its first screen. */
  html { overflow: visible !important; }
  table { max-width: 100%; }
  /* Senders often put plain text in <pre>, one paragraph per line. Wrap it
     like the plain text view does; authored white-space still wins. */
  pre, listing, xmp, plaintext { white-space: pre-wrap; }
  /* Beta.3 follows natural replaced-element sizing. Keep large images fitted
     by default; authored max-width rules still override this reader default. */
  img { max-width: 100%; }
  /* The fonts of a message that names none. As user-agent rules, any font
     the sender names wins, as it does in a browser. */
  html, body {
    font-family: Arial, "Liberation Sans", "Noto Sans", sans-serif;
  }
  /* The button that opens what a message repeats (renderer/quotes.rs) is the
     reader's, so no rule of the sender's changes it. */
  details[data-repeated], details[data-repeated] > summary:first-of-type,
  details[data-repeated] > summary:first-of-type > i {
    all: unset !important;
    display: block !important;
  }
  details[data-repeated] > summary:first-of-type {
    display: flex !important; align-items: center !important;
    justify-content: center !important; box-sizing: border-box !important;
    width: 36px !important; height: 18px !important;
    margin: 12px 0 !important; border-radius: 9px !important;
    background-color: #dfe2e9 !important; cursor: pointer !important;
  }
  details[data-repeated] > summary:first-of-type > i {
    width: 4px !important; height: 4px !important; margin: 0 2px !important;
    border-radius: 2px !important; background-color: #4a5064 !important;
  }
"#;

/// Blitz's default sheet followed by ours, each parsed once. Documents with the
/// same user-agent sheets also share Stylo's user-agent cascade data.
fn email_user_agent_sheets() -> Vec<UserAgentStylesheet> {
    static EMAIL: LazyLock<UserAgentStylesheet> =
        LazyLock::new(|| UserAgentStylesheet::parse(EMAIL_USER_AGENT_STYLE));
    vec![UserAgentStylesheet::default_sheet(), EMAIL.clone()]
}

pub(crate) fn render_timings_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("FLECTAR_RENDER_TIMINGS").is_some())
}

#[derive(Debug, Clone, PartialEq)]
pub struct EmailLink {
    /// Coordinates are normalized against the current logical Blitz layout
    /// width. The Slint overlay uses the same width when it is resized.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub url: String,
    pub name: String,
    /// What the link shows, which the warning before it opens compares
    /// with where it goes (#257). `name` can be a label only screen
    /// readers say.
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct InputModifiers {
    control: bool,
    shift: bool,
    alt: bool,
    meta: bool,
}

impl InputModifiers {
    pub const fn new(control: bool, shift: bool, alt: bool, meta: bool) -> Self {
        Self {
            control,
            shift,
            alt,
            meta,
        }
    }
}

pub struct PreparedEmail {
    document: HtmlDocument,
    appearance: AppearanceDocument,
    paint_cache: PaintCache,
    #[cfg(any(feature = "gpu-renderer", test))]
    node_count: usize,
    pub links: Vec<EmailLink>,
    pub notice: Option<String>,
    abort: Option<blitz_traits::net::AbortController>,
    resolved_size: (u32, u32, u32, u32, u32),
    /// A section was opened or closed since the message was prepared.
    sections_changed: bool,
}

impl Drop for PreparedEmail {
    fn drop(&mut self) {
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
    }
}

#[derive(Clone)]
pub struct RenderedEmailTile {
    pub image: slint::Image,
    /// Normalized against the logical email width, like link coordinates.
    pub y: f32,
    pub height: f32,
    /// Its pixels, which `image` doesn't have while they are packed.
    #[cfg(any(test, skia_window))]
    packed: Option<PackedTile>,
}

/// The pixels of a tile while the app isn't on the screen, and their size.
#[cfg(any(test, skia_window))]
#[derive(Clone)]
struct PackedTile {
    width: u32,
    height: u32,
    pixels: Rc<[u8]>,
}

#[cfg(any(test, skia_window))]
impl RenderedEmailTile {
    /// Pack its pixels if they shrink enough. `room` is where they are packed
    /// first.
    fn pack(&mut self, room: &mut Vec<u8>) {
        if self.packed.is_some() {
            return;
        }
        let Some(pixels) = self.image.to_rgba8_premultiplied() else {
            return;
        };
        if let Some(packed) = crate::packed_pixels::pack(pixels.as_bytes(), room) {
            self.packed = Some(PackedTile {
                width: pixels.width(),
                height: pixels.height(),
                pixels: packed.into(),
            });
            self.image = slint::Image::default();
        }
    }

    /// Returns whether it was packed.
    fn unpack(&mut self) -> bool {
        let Some(packed) = self.packed.take() else {
            return false;
        };
        let mut pixels = slint::SharedPixelBuffer::new(packed.width, packed.height);
        crate::packed_pixels::unpack(&packed.pixels, pixels.make_mut_bytes());
        self.image = slint::Image::from_rgba8_premultiplied(pixels);
        true
    }
}

pub struct RenderedEmail {
    pub tiles: Vec<RenderedEmailTile>,
    pub width: u32,
    pub height: u32,
    pub links: Vec<EmailLink>,
}

/// The width a reader needs for a message in a test, which can't be laid out in
/// a narrower one.
#[cfg(test)]
pub(crate) mod needed_width {
    use std::cell::Cell;

    thread_local! {
        static NEEDED: Cell<f32> = const { Cell::new(0.0) };
    }

    pub(crate) fn set(width: f32) {
        NEEDED.set(width);
    }

    pub(super) fn check(width: f32) {
        assert!(width >= NEEDED.get(), "too narrow for the message");
    }
}

#[cfg(test)]
impl RenderedEmail {
    /// Its tiles as one picture, for tests that look at what is painted where.
    fn picture(&self) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
        let bytes: Vec<u8> = self
            .tiles
            .iter()
            .flat_map(|tile| tile.image.to_rgba8().unwrap().as_bytes().to_vec())
            .collect();
        let height = bytes.len() as u32 / 4 / self.width;
        slint::SharedPixelBuffer::clone_from_slice(&bytes, self.width, height)
    }
}

/// What every message a window shows can share: Vello's GPU pipeline on
/// Slint's device, the CPU painter with its prepared glyphs and converted
/// images, and whether the window is suspended or the system is short of
/// memory. Each `GpuEmailRenderer` keeps one message, and renderers made with
/// the same backend paint with it in turn. The painter's image cache is keyed
/// by each image's own blob, so messages never see each other's images.
#[derive(Default)]
pub struct PaintBackend {
    suspended: bool,
    #[cfg(feature = "gpu-renderer")]
    renderer: Option<vello::Renderer>,
    #[cfg(feature = "gpu-renderer")]
    gpu_context: Option<(wgpu::Device, wgpu::Queue)>,
    #[cfg(feature = "gpu-renderer")]
    scene: vello::Scene,
    #[cfg(all(test, feature = "gpu-renderer"))]
    gpu_teardown_count: usize,
    cpu_painter: Option<CpuPainter>,
    /// No overscan is painted before this, after the system reported memory
    /// pressure.
    low_memory_until: Option<Instant>,
    /// Counts the times the GPU device was given up. Tiles painted before the
    /// last time may belong to a device that is gone, whichever renderer gave
    /// it up.
    device_generation: u64,
}

/// The CPU painter, the size it paints and the emoji it showed last.
struct CpuPainter {
    renderer: VelloCpuImageRenderer,
    size: (u32, u32),
    emoji: emoji_pictures::EmojiPictures,
}

impl PaintBackend {
    #[cfg(feature = "gpu-renderer")]
    fn shares_gpu(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        self.gpu_context
            .as_ref()
            .is_some_and(|(active_device, active_queue)| {
                active_device == device && active_queue == queue
            })
    }
}

/// How much of what is missing one call paints on the CPU.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PaintExtent {
    /// The tiles in view and the ones around them.
    Everything,
    /// The tiles in view, for a message that has just opened or changed.
    /// `needs_margin` tells whether there are more to paint around them.
    InView,
    /// As much as `SCROLL_STEP_BUDGET` allows, for a scroll: the tiles in view
    /// and then the ones around them. What showed before is painted in any case.
    ScrollStep,
}

pub struct GpuEmailRenderer {
    backend: Rc<RefCell<PaintBackend>>,
    /// The backend's `device_generation` when `tiles` were painted.
    tiles_generation: u64,
    email: Option<PreparedEmail>,
    last_size: Option<(u32, u32, u32, u32, u32)>,
    dirty: bool,
    paint_dirty: bool,
    painted_marks: PaintedMarks,
    /// The size messages are prepared at, as `prepare_for` was told.
    preparation_size: (u32, u32, u32, u32, u32),
    appearance: EmailAppearance,
    pub loaded_key: Option<(u64, bool)>,
    /// What the message shown repeats, once its body is in.
    pub repeated_end: Option<flectar_mail_core::repeated_text::RepeatedEnd>,
    /// The same of the message that a hidden window let go of, by its number.
    /// It comes back as it was, whatever is found meanwhile.
    pub left_end: Option<(i32, flectar_mail_core::repeated_text::RepeatedEnd)>,
    pub zoom: f32,
    pub auto_fit: bool,
    fit_viewport: Option<(f32, f32)>,
    pub layout_width: f32,
    pub notice: Option<String>,
    pub metadata_revision: u64,
    pub layout_count: u64,
    pub tile_count: u64,
    active_document: Arc<AtomicUsize>,
    resources: crate::remote::ResourceLedger,
    resource_priorities: crate::remote::ResourcePriorities,
    image_priority_window: Option<(usize, u64, u32, u32)>,
    /// The document and its `metadata_revision` that pictures were last decoded
    /// for.
    images_decoded_for: Option<(usize, u64)>,
    pub(crate) press_link: Option<(f32, f32, String)>,
    /// Where a press on a section's summary began, and that section.
    pub(crate) press_section: Option<(f32, f32, NodeId)>,
    pub(crate) activation: Option<String>,
    pub(crate) selection_anchor: Option<(NodeId, usize)>,
    pub(crate) selection_focus: Option<(NodeId, usize)>,
    // At a direction change the same byte offset has two visual positions.
    focus_affinity: parley::layout::Affinity,
    /// The word, or paragraph, a double click, triple click or long press
    /// selected, which a drag that follows grows from and never shrinks below.
    pub(crate) selection_unit: Option<(NodeId, usize, usize)>,
    /// Cached inline-root order for the current document (updated when a
    /// document loads or a `<details>` section toggles), so handle sorting and
    /// word drags don't walk the DOM on every repaint or pointer move.
    pub(crate) unit_order: Vec<NodeId>,
    /// Where a long press landed, so small finger jitter before lifting
    /// doesn't grow the selection until the pointer moves past touch slop.
    pub(crate) long_press_origin: Option<(f32, f32)>,
    /// Which selection endpoint an active touch handle drag moves (`Some(true)`
    /// for `selection_anchor`, `Some(false)` for `selection_focus`), chosen in
    /// text order when the drag starts so `anchor` and `focus` keep their
    /// keyboard meaning.
    pub(crate) handle_drags_anchor: Option<bool>,
    /// When true (the live CPU reader path), selection highlights are drawn as
    /// Slint overlay rectangles rather than baked into CPU tiles, avoiding
    /// tile re-rasterization and keeping resting and active selections identical.
    pub(crate) overlay_selection: bool,
    pub(crate) click_count: u8,
    pub(crate) find_matches: Vec<FindMatch>,
    pub(crate) find_index: usize,
    pub(crate) find_query: String,
    pub(crate) find_revision: u64,

    /// Tiles in view are missing.
    region_dirty: bool,
    /// Paints the tiles around the view once the reader has been at rest.
    pub(crate) margin_timer: slint::Timer,
    content_height: f32,
    /// The part of the message in view, in document pixels.
    visible_scroll_y: f32,
    visible_height: f32,
    /// What the view keeps in its place through the next layout, which pictures
    /// asked for.
    reading_place: Option<ReadingPlace>,
    /// How far the view moved for that since the reader was last told, in
    /// logical pixels.
    pub(crate) view_moved: Cell<f32>,
    tiles: BTreeMap<u32, RenderedEmailTile>,
    /// The tiles of the last frame, which show until the next one.
    shown_tiles: Vec<u32>,
    /// Height of `tiles` in document pixels, a whole number of device pixels.
    tile_height: f32,
    /// The document the GPU couldn't paint, until its zoom is chosen anew.
    #[cfg(any(feature = "gpu-renderer", test))]
    gpu_refused: Option<usize>,
    pointer_down: bool,
    last_pointer_down: Option<(PressTime, f32, f32)>,
    press_time: PressTime,
    resource_runtime: Option<tokio::runtime::Handle>,
    net_provider: Option<Arc<dyn NetProvider>>,
    net_waker: Option<Arc<dyn NetWaker>>,
    remote_resources_enabled: bool,
    resource_poll_ticks: Arc<AtomicU8>,
    resource_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for GpuEmailRenderer {
    fn default() -> Self {
        Self::with_backend(Rc::default())
    }
}

impl GpuEmailRenderer {
    /// A renderer that paints with `backend`, which other renderers may share.
    pub fn with_backend(backend: Rc<RefCell<PaintBackend>>) -> Self {
        let tiles_generation = backend.borrow().device_generation;
        Self {
            backend,
            tiles_generation,
            email: None,
            last_size: None,
            dirty: false,
            paint_dirty: false,
            painted_marks: PaintedMarks::default(),
            preparation_size: initial_layout_size(),
            appearance: EmailAppearance::default(),
            loaded_key: None,
            repeated_end: None,
            left_end: None,
            zoom: 1.0,
            auto_fit: false,
            fit_viewport: None,
            layout_width: 520.0,
            notice: None,
            metadata_revision: 0,
            layout_count: 0,
            tile_count: 0,
            active_document: Arc::new(AtomicUsize::new(usize::MAX)),
            resources: Arc::default(),
            resource_priorities: Arc::default(),
            image_priority_window: None,
            images_decoded_for: None,
            press_link: None,
            press_section: None,
            activation: None,
            selection_anchor: None,
            selection_focus: None,
            focus_affinity: parley::layout::Affinity::Downstream,
            selection_unit: None,
            unit_order: Vec::new(),
            long_press_origin: None,
            handle_drags_anchor: None,
            overlay_selection: false,
            click_count: 0,
            find_matches: Vec::new(),
            find_index: 0,
            find_query: String::new(),
            find_revision: 0,
            region_dirty: false,
            margin_timer: slint::Timer::default(),
            content_height: MIN_EMAIL_SURFACE_HEIGHT,
            visible_scroll_y: 0.0,
            visible_height: INITIAL_HEIGHT as f32,
            reading_place: None,
            view_moved: Cell::new(0.0),
            tiles: BTreeMap::new(),
            shown_tiles: Vec::new(),
            tile_height: CPU_TILE_ROWS as f32,
            #[cfg(any(feature = "gpu-renderer", test))]
            gpu_refused: None,
            pointer_down: false,
            last_pointer_down: None,
            press_time: PressTime::default(),
            resource_runtime: None,
            net_provider: None,
            net_waker: None,
            remote_resources_enabled: false,
            resource_poll_ticks: Arc::new(AtomicU8::new(0)),
            resource_notifier: None,
        }
    }

    /// Drop tiles that a GPU device given up through another renderer owns.
    fn catch_up_with_device(&mut self) {
        let generation = self.backend.borrow().device_generation;
        if self.tiles_generation != generation {
            self.tiles_generation = generation;
            self.forget_device_tiles();
        }
    }

    /// The tiles may be textures on a device that is gone, so paint them
    /// again and lay the message out for whichever device comes next.
    fn forget_device_tiles(&mut self) {
        self.last_size = None;
        self.dirty = self.email.is_some();
        self.region_dirty = self.email.is_some();
        self.tiles.clear();
    }

    /// Notify the UI event loop when Blitz has completed a resource request.
    /// This avoids an always-running timer while keeping the DOM on its owning
    /// Slint thread.
    pub fn set_resource_notifier(&mut self, notifier: Arc<dyn Fn() + Send + Sync>) {
        self.resource_notifier = Some(notifier);
    }

    /// Whether this document should bypass Vello GPU scene submission.
    ///
    /// Parsing, layout, links, selection and tiled painting remain unchanged;
    /// only the final tile backend switches to the bounded software renderer.
    /// That includes one the GPU has failed to paint, which would only fail
    /// again, and cost the tiles painted for it.
    #[cfg(any(feature = "gpu-renderer", test))]
    pub fn prefers_software_rendering(&self) -> bool {
        self.email.as_ref().is_some_and(|email| {
            email.node_count > MAX_GPU_EMAIL_NODES || self.gpu_refused == Some(email.document.id())
        })
    }

    #[cfg(any(feature = "gpu-renderer", test))]
    fn refuse_gpu(&mut self) {
        self.gpu_refused = self.email.as_ref().map(|email| email.document.id());
    }

    /// Enable Blitz sub-resource loading on the application's existing Tokio
    /// runtime. The short poll window handles image decode completion without
    /// making the Slint render loop spin continuously.
    pub fn configure_resources(
        &mut self,
        runtime: tokio::runtime::Handle,
        allow_remote: bool,
    ) -> Result<(), String> {
        let poll_ticks = Arc::clone(&self.resource_poll_ticks);
        let notifier = self.resource_notifier.clone();
        let active = self.active_document.clone();
        let waker: Arc<dyn NetWaker> = Arc::new(move |document_id| {
            if active.load(Ordering::Acquire) != document_id {
                return;
            }
            poll_ticks.store(1, Ordering::Release);
            if let Some(notifier) = notifier.as_ref() {
                notifier();
            }
        });
        self.net_provider = Some(crate::remote::email_image_provider_prioritized(
            Arc::clone(&waker),
            allow_remote,
            self.resources.clone(),
            self.resource_priorities.clone(),
        )?);
        self.net_waker = Some(waker);
        self.remote_resources_enabled = allow_remote;
        self.resource_runtime = Some(runtime);
        Ok(())
    }

    /// Say how large the reader is, in logical pixels, and its display scale,
    /// so that a message is prepared with the layout it shows with.
    pub fn prepare_for(&mut self, width: f32, height: f32, scale: f32) {
        self.preparation_size = layout_size(width, height, scale, self.opening_zoom());
    }

    /// The zoom a message opens at. One fitted to the reader is measured at
    /// 100% first, whatever the last one was zoomed to.
    fn opening_zoom(&self) -> f32 {
        if self.auto_fit { 1.0 } else { self.zoom }
    }

    pub fn prepare_email_html(
        &self,
        html: &str,
        allow_remote_override: bool,
    ) -> Result<PreparedEmail, String> {
        self.prepare_scanned_html(
            &ScannedHtml::new(html),
            allow_remote_override,
            &Repeated::default(),
        )
    }

    pub fn prepare_scanned_html(
        &self,
        html: &ScannedHtml,
        allow_remote_override: bool,
        repeated: &Repeated,
    ) -> Result<PreparedEmail, String> {
        let _runtime = self
            .resource_runtime
            .as_ref()
            .map(tokio::runtime::Handle::enter);
        let provider = if allow_remote_override && !self.remote_resources_enabled {
            self.net_waker
                .as_ref()
                .map(|waker| {
                    crate::remote::email_image_provider_prioritized(
                        Arc::clone(waker),
                        true,
                        self.resources.clone(),
                        self.resource_priorities.clone(),
                    )
                })
                .transpose()?
        } else {
            self.net_provider.clone()
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            needed_width::check(f32::from_bits(self.preparation_size.3));
            prepare_email_html_at_with_font_ctx(
                html,
                provider,
                Some(&self.resources),
                self.preparation_size,
                build_email_font_ctx(),
                self.appearance,
                repeated,
            )
        }))
        .unwrap_or_else(|_| {
            Err("This message could not be laid out. Use the plain text view.".into())
        })
    }

    /// Incorporate completed image/font requests into the retained DOM.
    /// Returns true while a bounded post-load polling window is active.
    pub fn poll_resources(&mut self) -> bool {
        // Resource notifications coalesce into one pending poll.
        let ticks = self.resource_poll_ticks.swap(0, Ordering::AcqRel);
        if ticks == 0 {
            return false;
        }

        let _runtime = self
            .resource_runtime
            .as_ref()
            .map(tokio::runtime::Handle::enter);
        if self.email.is_some() {
            let drain = std::panic::AssertUnwindSafe(|| self.drain_updates());
            let result = std::panic::catch_unwind(drain);
            match result {
                Ok(_) => {
                    self.metadata_revision += 1;
                }
                Err(_) => {
                    self.clear();
                    self.notice = Some("Image processing failed. Use the plain text view.".into());
                }
            }
        }
        true
    }

    /// Take in what arrived for the message, and note what shows before a
    /// layout that needs.
    fn drain_updates(&mut self) {
        let Some(email) = self.email.as_mut() else {
            return;
        };
        let laid_out = !self.dirty;
        drain_email_updates(
            email,
            &self.resources,
            &mut self.dirty,
            &mut self.region_dirty,
            &mut self.tiles,
            &mut self.metadata_revision,
            self.tile_height,
        );
        if laid_out && self.dirty {
            self.note_reading_place();
        }
    }

    /// Before the layout that pictures asked for.
    fn note_reading_place(&mut self) {
        let view = (self.visible_scroll_y, self.visible_height);
        self.reading_place = self
            .email
            .as_ref()
            .and_then(|email| ReadingPlace::of(&email.document, &self.unit_order, view, self.zoom));
    }

    pub fn set_email(&mut self, mut email: PreparedEmail) {
        if email.appearance.colors != self.appearance {
            email.appearance.colors = self.appearance;
            let mut viewport = email.document.get_viewport();
            viewport.color_scheme = self.appearance.scheme();
            email.document.set_viewport(viewport);
            email.appearance.resolve(&mut email.document);
            email.links =
                collect_email_links(&email.document, f32::from_bits(email.resolved_size.3));
        }
        self.fit_viewport = None;
        self.zoom = self.opening_zoom();
        // Abort and drop the previous document before pruning its resource
        // state. A late decode sees the abort signal and cannot reinsert it.
        self.active_document.store(usize::MAX, Ordering::Release);
        drop(self.email.take());
        self.resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(id, _), _| *id == email.document.id());
        self.active_document
            .store(email.document.id(), Ordering::Release);
        self.notice = email.notice.clone();
        self.last_size = Some(email.resolved_size);
        self.content_height = content_surface_height(&email.document);
        self.layout_width =
            content_surface_width(&email.document, f32::from_bits(email.resolved_size.3))
                * self.zoom;
        if self.content_height >= MAX_EMAIL_SURFACE_HEIGHT
            || self.layout_width / self.zoom >= 4096.0
        {
            self.notice = Some(LIMITED_SURFACE.into());
        }
        self.unit_order = details::inline_roots(&email.document);
        self.email = Some(email);
        self.layout_count += 1;
        self.metadata_revision += 1;
        self.selection_anchor = None;
        self.selection_focus = None;
        self.selection_unit = None;
        self.long_press_origin = None;
        self.handle_drags_anchor = None;
        self.painted_marks = PaintedMarks::default();
        self.find_matches.clear();
        self.find_query.clear();
        self.backend.borrow_mut().cpu_painter = None;
        // Completions may have arrived while the document was being prepared.
        self.resource_poll_ticks.store(1, Ordering::Release);
        self.dirty = false;
        self.paint_dirty = false;
        self.region_dirty = true;
        self.visible_scroll_y = 0.0;
        self.reading_place = None;
        self.view_moved.set(0.0);
        self.tiles.clear();
        self.shown_tiles.clear();
        self.pointer_down = false;
        self.press_link = None;
        self.press_section = None;
        self.activation = None;
        self.click_count = 0;
        self.last_pointer_down = None;
        self.update_image_priorities();
    }

    /// Lay the message out now, at the size it was last drawn at, after the
    /// reader changed its content. Returns false before it was first laid out.
    fn relayout_now(&mut self) -> bool {
        let (Some(size), Some(email)) = (self.last_size, self.email.as_mut()) else {
            self.dirty = true;
            return false;
        };
        email.appearance.page_changed();
        let layout = lay_out_email(email, size, self.zoom);
        self.unit_order = details::inline_roots(&email.document);
        self.layout_count += 1;
        self.metadata_revision += 1;
        self.content_height = layout.content_height;
        self.layout_width = layout.width;
        if layout.limited {
            self.notice = Some(LIMITED_SURFACE.into());
        }
        self.tiles.clear();
        self.dirty = false;
        self.region_dirty = true;
        true
    }

    pub(crate) fn appearance(&self) -> EmailAppearance {
        self.appearance
    }

    /// Change presentation without reparsing the message or refetching images.
    pub(crate) fn set_appearance(&mut self, colors: EmailAppearance) -> bool {
        if self.appearance == colors {
            return false;
        }
        let compared = self.appearance.number() == colors.number();
        self.appearance = colors;
        if let Some(email) = self.email.as_mut() {
            email.appearance.colors = colors;
            if !compared {
                quotes::open(&mut email.document);
            }
        }
        self.dirty = true;
        self.fit_viewport = None;
        self.tiles.clear();
        true
    }

    /// Keep the document, selection and scroll position, but release pixels
    /// and raster scratch space while the native window is in the tray. No
    /// renderer that shares the backend paints until it is resumed.
    pub fn set_suspended(&mut self, suspended: bool) {
        let mut backend = self.backend.borrow_mut();
        backend.suspended = suspended;
        if suspended {
            self.tiles.clear();
            backend.cpu_painter = None;
            if let Some(email) = self.email.as_mut() {
                email.paint_cache.clear();
            }
            #[cfg(feature = "gpu-renderer")]
            {
                backend.scene = vello::Scene::new();
            }
        }
        drop(backend);
        self.last_size = None;
        self.dirty = self.email.is_some();
    }

    pub fn clear(&mut self) {
        // A document replacement is not a graphics-device teardown. Keep the
        // Vello pipeline and its shared Slint WGPU device alive across message
        // switches; rebuilding it for every click can fail under transient
        // driver pressure. RenderingTeardown and an actual device mismatch
        // still call `teardown_gpu()` explicitly.
        self.active_document.store(usize::MAX, Ordering::Release);
        self.email = None;
        self.notice = None;
        self.resource_priorities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.find_matches.clear();
        self.find_query.clear();
        self.loaded_key = None;
        self.paint_dirty = false;
        self.painted_marks = PaintedMarks::default();
        self.selection_anchor = None;
        self.selection_focus = None;
        self.selection_unit = None;
        self.unit_order.clear();
        self.long_press_origin = None;
        self.handle_drags_anchor = None;
        self.metadata_revision += 1;
        self.resource_poll_ticks.store(0, Ordering::Release);
        self.backend.borrow_mut().cpu_painter = None;
        self.last_size = None;
        self.dirty = false;
        self.region_dirty = false;
        self.margin_timer.stop();
        self.tiles.clear();
        self.shown_tiles.clear();
        self.pointer_down = false;
        self.press_link = None;
        self.press_section = None;
        self.activation = None;
        self.click_count = 0;
        self.last_pointer_down = None;
    }

    #[cfg(feature = "gpu-renderer")]
    pub fn shares_gpu(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        self.backend.borrow().shares_gpu(device, queue)
    }

    #[cfg(feature = "gpu-renderer")]
    pub fn initialize_gpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<(), String> {
        let replaced = {
            let backend = self.backend.borrow();
            backend.gpu_context.is_some() && !backend.shares_gpu(device, queue)
        };
        if replaced {
            self.teardown_gpu();
        }
        let mut backend = self.backend.borrow_mut();
        if backend.renderer.is_none() {
            backend.renderer = Some(
                vello::Renderer::new(
                    device,
                    vello::RendererOptions {
                        use_cpu: false,
                        // Area AA is the lowest-memory Vello pipeline and is
                        // sufficient for email text and vector decoration.
                        antialiasing_support: vello::AaSupport::area_only(),
                        num_init_threads: NonZeroUsize::new(1),
                        pipeline_cache: None,
                    },
                )
                .map_err(|error| format!("could not initialize Vello GPU renderer: {error:?}"))?,
            );
            backend.gpu_context = Some((device.clone(), queue.clone()));
        }

        Ok(())
    }

    /// Drop resources tied to Slint's WGPU device. The next frame will build
    /// the small Vello pipeline again against the new device after a suspend,
    /// display change, or Android surface recreation. Renderers that share the
    /// backend drop their tiles before they paint again.
    #[cfg(feature = "gpu-renderer")]
    pub fn teardown_gpu(&mut self) {
        {
            let mut backend = self.backend.borrow_mut();
            #[cfg(test)]
            {
                backend.gpu_teardown_count += 1;
            }
            backend.renderer = None;
            backend.gpu_context = None;
            backend.scene = vello::Scene::new();
            backend.device_generation += 1;
            self.tiles_generation = backend.device_generation;
        }
        self.forget_device_tiles();
    }

    /// Under memory pressure: keep the document and the tiles on screen, and
    /// drop the overscan tiles, the painter with its image cache, and the paint
    /// cache. Until `until` no overscan is painted, as WebKit keeps its tiles
    /// to the visible area under pressure. Returns whether tiles that show were
    /// dropped, which those of an app off the screen don't.
    /// Renderers that share the backend paint no overscan either, and keep
    /// their own tiles until they are given the same call.
    pub fn release_caches(&mut self, until: Instant) -> bool {
        {
            let mut backend = self.backend.borrow_mut();
            backend.low_memory_until = Some(until);
            backend.cpu_painter = None;
            #[cfg(feature = "gpu-renderer")]
            {
                backend.scene = vello::Scene::new();
            }
        }
        let visible = self.tile_range(0);
        let before = self.tiles.len();
        self.tiles.retain(|index, _| visible.contains(index));
        if let Some(email) = self.email.as_mut() {
            email.paint_cache.clear();
        }
        #[cfg(any(test, skia_window))]
        if self.tiles.values().any(|tile| tile.packed.is_some()) {
            return false;
        }
        self.tiles.len() != before
    }

    /// The app left the screen: pack the tiles. The view has to let go of
    /// them, and takes [`Self::retained_tiles`] after [`Self::unpack_tiles`].
    #[cfg(any(test, skia_window))]
    pub fn pack_tiles(&mut self) {
        let mut room = Vec::new();
        for tile in self.tiles.values_mut() {
            tile.pack(&mut room);
        }
    }

    /// The app comes back to the screen, or paints off it. Returns whether any
    /// tile was packed.
    #[cfg(any(test, skia_window))]
    pub fn unpack_tiles(&mut self) -> bool {
        let mut unpacked = false;
        for tile in self.tiles.values_mut() {
            unpacked |= tile.unpack();
        }
        unpacked
    }

    /// Once painting stops, give back the CPU painter's working memory. Its
    /// render context keeps every buffer at the size the busiest tile needed.
    /// Resizing builds a new context and keeps the prepared glyphs. Its copies
    /// of the pictures it painted go as well, as the document has them, so the
    /// next tile converts those it shows again.
    pub fn release_paint_buffers(&mut self) {
        // Like the idle hook with the renderer, skip a backend in use.
        let Ok(mut backend) = self.backend.try_borrow_mut() else {
            return;
        };
        if let Some(painter) = backend.cpu_painter.as_mut() {
            let (width, height) = painter.size;
            painter.renderer.resize(width, height);
            painter.renderer.clear_image_cache();
        }
    }

    /// The tiles held now, for the view after `release_caches`.
    pub fn retained_tiles(&self) -> Vec<RenderedEmailTile> {
        self.tiles.values().cloned().collect()
    }

    /// Tiles painted beyond each edge of the viewport.
    fn overscan(&self) -> u32 {
        if self
            .backend
            .borrow()
            .low_memory_until
            .is_some_and(|until| Instant::now() < until)
        {
            0
        } else {
            EMAIL_TILE_OVERSCAN
        }
    }

    /// Say which part of the message shows: `height` logical pixels from
    /// `top`, counted from where its body starts. `top` is negative while the
    /// view starts above the body, as over the message's heading. Returns
    /// whether tiles in view or around it are missing, or some are held that
    /// neither needs any more.
    pub fn set_visible_region(&mut self, top: f32, height: f32) -> bool {
        let bottom = (top + height) / self.zoom;
        self.visible_scroll_y = (top / self.zoom).max(0.0);
        self.visible_height = (bottom - self.visible_scroll_y).max(1.0);
        if self.reading_place.is_some() {
            self.note_reading_place();
        }
        self.update_image_priorities();
        self.region_dirty = self.shows_blank();
        !self.is_settled()
    }

    /// The part of the message that shows, as `set_visible_region` takes it.
    pub fn visible_region(&self) -> (f32, f32) {
        (
            self.visible_scroll_y * self.zoom,
            self.visible_height * self.zoom,
        )
    }

    /// The tiles in view, and as many as `overscan` beyond each edge of it.
    fn tile_range(&self, overscan: u32) -> std::ops::RangeInclusive<u32> {
        desired_tile_range(
            self.visible_scroll_y,
            self.visible_height,
            self.content_height,
            self.tile_height,
            overscan,
        )
    }

    /// After a layout, or once pictures arrived: have the large ones decoded at
    /// the size they show, those near the view first.
    fn decode_shown_images(&mut self) {
        let Some(email) = self.email.as_mut() else {
            return;
        };
        let shown = (email.document.id(), self.metadata_revision);
        if self.dirty || self.images_decoded_for == Some(shown) {
            return;
        }
        self.images_decoded_for = Some(shown);
        let _runtime = self
            .resource_runtime
            .as_ref()
            .map(tokio::runtime::Handle::enter);
        email.document.decode_shown_images();
    }

    fn update_image_priorities(&mut self) {
        let Some(email) = self.email.as_ref() else {
            return;
        };
        let range = self.tile_range(self.overscan());
        let window = (
            email.document.id(),
            self.metadata_revision,
            *range.start(),
            *range.end(),
        );
        if self.image_priority_window == Some(window) {
            return;
        }
        self.image_priority_window = Some(window);
        let top = self.visible_scroll_y - self.tile_height;
        let bottom = self.visible_scroll_y + self.visible_height + self.tile_height;
        let mut priorities = std::collections::HashSet::new();
        // Only elements with images are inspected; the shared scheduler holds no
        // DOM or image buffers and reorders requests that have not started yet.
        let mut add = |node: &blitz_dom::Node| {
            let Some(element) = node.element_data() else {
                return;
            };
            if element.name.local.as_str() != "img"
                && element.background_images.is_empty()
                && element.content_image.is_none()
            {
                return;
            }
            let y = node.absolute_position(0.0, 0.0).y;
            if y > bottom || y + node.final_layout().size.height < top {
                return;
            }
            // What a closed section hides has no place, so it isn't in view.
            if email
                .document
                .node_chain(node.id)
                .iter()
                .any(|&id| details::hidden_by_closed_section(&email.document, id))
            {
                return;
            }
            if let Some(src) = node.attr(local_name!("src"))
                && let Ok(url) = email.document.base_url().join(src)
            {
                priorities.insert(crate::remote::resource_key(
                    email.document.id(),
                    url.as_str(),
                ));
            }
            for image in element
                .background_images
                .iter()
                .flatten()
                .chain(element.content_image.as_deref())
            {
                priorities.insert(crate::remote::resource_key(
                    email.document.id(),
                    image.url.as_str(),
                ));
            }
        };
        email.document.visit(|_, node| {
            add(node);
            for id in [node.before(), node.after()].into_iter().flatten() {
                if let Some(generated) = email.document.get_node(id) {
                    add(generated);
                }
            }
        });
        let mut current = self
            .resource_priorities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != priorities {
            *current = priorities;
            drop(current);
            crate::remote::reprioritize_images();
        }
    }

    /// Tells when the press was made that [`handle_pointer_event`](Self::handle_pointer_event) gets
    /// next. A busy app gets to it later.
    pub(crate) fn set_press_time(&mut self, press: Option<PressTime>) {
        self.press_time = press.unwrap_or_default();
    }

    /// Forward a Slint pointer event into Blitz's normal DOM event driver.
    /// Blitz owns hit testing and selection geometry; Slint only supplies the
    /// pointer coordinates in the email content's logical coordinate space.
    pub fn handle_pointer_event(
        &mut self,
        x: f32,
        y: f32,
        kind: &str,
        input_modifiers: InputModifiers,
    ) -> bool {
        self.pointer_input(x / self.zoom, y / self.zoom, kind, input_modifiers)
    }

    /// Forward a Slint keyboard event. Returns selected text when the DOM's
    /// copy shortcut is pressed so the UI can perform the platform clipboard
    /// operation through Slint's native clipboard support.
    pub fn handle_key_event(
        &mut self,
        text: &str,
        pressed: bool,
        _repeat: bool,
        input_modifiers: InputModifiers,
    ) -> Option<String> {
        if !pressed {
            return None;
        }
        let (key, _) = slint_key_to_blitz_key(text);
        if input_modifiers.control || input_modifiers.meta {
            if text.eq_ignore_ascii_case("a") {
                self.select_all();
                return None;
            }
            if text.eq_ignore_ascii_case("c") {
                return self.selected_text();
            }
        }
        self.move_selection(key, input_modifiers);
        None
    }

    /// Select all inline text in the retained Blitz document.
    pub fn select_all(&mut self) -> bool {
        let Some(email) = self.email.as_mut() else {
            return false;
        };

        // In layout order, which includes the anonymous blocks that hold text
        // next to a block.
        let inline_roots: Vec<_> = details::inline_roots(&email.document)
            .into_iter()
            .filter_map(|node_id| {
                let layout = email
                    .document
                    .get_node(node_id)?
                    .element_data()?
                    .inline_layout_data
                    .as_deref()?;
                (!layout.text.is_empty()).then_some((node_id, layout.text.len()))
            })
            .collect();

        let Some(&(first_node, _)) = inline_roots.first() else {
            return false;
        };
        let Some(&(last_node, last_len)) = inline_roots.last() else {
            return false;
        };
        email
            .document
            .set_text_selection(first_node, 0, last_node, last_len);
        self.selection_anchor = Some((first_node, 0));
        self.selection_focus = Some((last_node, last_len));
        self.focus_affinity = parley::layout::Affinity::Upstream;
        self.paint_dirty = true;
        true
    }

    pub fn selected_text(&self) -> Option<String> {
        self.email
            .as_ref()
            .and_then(|email| email.document.get_selected_text())
    }

    pub fn has_selection(&self) -> bool {
        self.email
            .as_ref()
            .is_some_and(|email| email.document.has_text_selection())
    }

    pub fn has_document(&self) -> bool {
        self.email.is_some()
    }

    /// Draw text selection only as Slint overlay rects on CPU tiles instead of
    /// baking it into rasterized tile pixels.
    pub fn set_overlay_selection(&mut self, enabled: bool) {
        self.overlay_selection = enabled;
    }

    pub fn overlay_selection(&self) -> bool {
        self.overlay_selection
    }

    /// The backend it paints with, for renderers that share it.
    pub fn backend(&self) -> Rc<RefCell<PaintBackend>> {
        Rc::clone(&self.backend)
    }

    /// The height of the message as it's shown, in logical pixels.
    pub fn displayed_height(&self) -> f32 {
        if self.email.is_some() {
            self.content_height * self.zoom
        } else {
            0.0
        }
    }

    /// Out of view, hold no pixels. The next region in view is painted again.
    pub fn set_offscreen(&mut self) {
        self.tiles.clear();
        self.region_dirty = self.email.is_some();
    }

    /// Without a message there is nothing to paint, wherever the pane scrolls.
    pub fn needs_repaint(&self) -> bool {
        let backend = self.backend.borrow();
        let device_lost = self.tiles_generation != backend.device_generation;
        self.email.is_some()
            && !backend.suspended
            && (self.dirty || self.paint_dirty || self.region_dirty || device_lost)
    }

    /// Whether tiles around the view are still to be painted, which can wait,
    /// unlike what `needs_repaint` is about.
    pub fn needs_margin(&self) -> bool {
        !self.backend.borrow().suspended && self.lacks_tiles(self.overscan())
    }

    /// Whether part of the view has no tile, and would show blank.
    fn shows_blank(&self) -> bool {
        self.lacks_tiles(0)
    }

    fn lacks_tiles(&self, overscan: u32) -> bool {
        self.email.is_some()
            && self
                .tile_range(overscan)
                .any(|index| !self.tiles.contains_key(&index))
    }

    /// Whether one pass paints all that is missing in view, as it does for a
    /// frame of a flick. A jump takes more, as does a message that changed.
    pub fn one_pass_fills_view(&self) -> bool {
        let in_view = self.tile_range(0);
        let missing = in_view
            .clone()
            .filter(|index| !self.tiles.contains_key(index))
            .collect();
        !self.dirty && !self.paint_dirty && tile_passes(missing, in_view).len() <= 1
    }

    /// Whether the tiles held are the ones in view and around it, no fewer and
    /// no more.
    pub fn is_settled(&self) -> bool {
        self.email.is_none()
            || self
                .tiles
                .keys()
                .copied()
                .eq(self.tile_range(self.overscan()))
    }

    /// Configure automatic fitting for either renderer.
    pub fn set_auto_fit(&mut self, enabled: bool) {
        self.auto_fit = enabled;
        self.fit_viewport = None;
        self.dirty = true;
        #[cfg(any(feature = "gpu-renderer", test))]
        {
            self.gpu_refused = None;
        }
    }

    /// Zoom a message that is wider than the reader, which is `fit` large, out
    /// to its width. `full` is the size it's measured at for that, at 100%.
    /// Returns it when the message shows with that layout, so that only
    /// measuring is left of laying it out.
    fn fit_to_viewport(
        &mut self,
        fit: (f32, f32),
        full: (u32, u32, u32, u32, u32),
    ) -> Option<(u32, u32, u32, u32, u32)> {
        let _runtime = self
            .resource_runtime
            .as_ref()
            .map(tokio::runtime::Handle::enter);
        if !self.auto_fit {
            return None;
        }
        self.drain_updates();
        let email = self.email.as_mut()?;
        if !self.dirty && self.fit_viewport == Some(fit) {
            return None;
        }
        // Measure authored overflow at 100%, then lay out the final viewport
        // at the chosen scale. Recompute when resized or resources change. A
        // message that has just been prepared is laid out at 100% already.
        let laid_out = !self.dirty && self.zoom == 1.0 && self.last_size == Some(full);
        if !laid_out {
            resolve_email(email, full);
        }
        let width = f32::from_bits(full.3);
        let natural = content_surface_width(&email.document, width);
        // Reflowable prose and table cells are handled by the user-agent
        // stylesheet above. Keep this lower bound only for genuinely authored
        // fixed-width designs, so those layouts cannot make the body illegible.
        // Any residual overflow from a fixed design remains reachable.
        let zoom = (width / natural.max(1.0)).clamp(MIN_EMAIL_ZOOM, 1.0);
        // The view stays as large, so it shows more of a message zoomed out.
        self.visible_scroll_y *= self.zoom / zoom;
        self.visible_height *= self.zoom / zoom;
        self.zoom = zoom;
        self.fit_viewport = Some(fit);
        if laid_out && zoom == 1.0 {
            return None;
        }
        if !laid_out && zoom != 1.0 {
            self.layout_count += 1;
        }
        self.last_size = None;
        self.dirty = zoom != 1.0;
        (!self.dirty).then_some(full)
    }

    /// Follow a change of the reader's height alone, as a notice row above the
    /// body makes from one message to the next, the way a browser follows a
    /// resize: Blitz styles again only what depends on the viewport, and lays
    /// out again only the boxes whose size depends on it. When it styled
    /// nothing again and moved no box, the tiles, links and fit stay. When it
    /// only moved boxes, the appearance still fits the styles, and this
    /// returns `size`, at which the next layout only measures the message.
    /// Anything else is left to the full layout, at `size` and for the reader
    /// size `fit`.
    fn follow_height(
        &mut self,
        size: (u32, u32, u32, u32, u32),
        fit: (f32, f32),
    ) -> Option<(u32, u32, u32, u32, u32)> {
        let _runtime = self
            .resource_runtime
            .as_ref()
            .map(tokio::runtime::Handle::enter);
        let last = self.last_size?;
        if self.dirty || last == size || (last.0, last.2, last.3) != (size.0, size.2, size.3) {
            return None;
        }
        if self.auto_fit && self.fit_viewport.map(|(width, _)| width) != Some(fit.0) {
            return None;
        }
        self.drain_updates();
        let email = self.email.as_mut()?;
        if self.dirty || email.document.has_pending_critical_resources() {
            return None;
        }
        let start = render_timings_enabled().then(Instant::now);
        let styles = style_identity(&email.document);
        let boxes = layout_geometry(&email.document);
        email.document.set_viewport(Viewport::new(
            size.0,
            size.1,
            f32::from_bits(size.2),
            email.appearance.colors.scheme(),
        ));
        email.document.resolve(0.0);
        // The appearance is worked out from the message's own styles, which
        // its colors may hide, so any style made again calls for it again.
        let restyled = style_identity(&email.document) != styles;
        if restyled {
            email.appearance.page_changed();
        }
        let moved = restyled || layout_geometry(&email.document) != boxes;
        if let Some(start) = start {
            eprintln!(
                "email height change: {} in {:.2}ms",
                if restyled {
                    "restyled"
                } else if moved {
                    "moved"
                } else {
                    "kept"
                },
                start.elapsed().as_secs_f64() * 1000.0
            );
        }
        // A fit at 100% holds while the message still fits the width. The one
        // of a message zoomed out was measured at 100%, which a layout zoomed
        // out doesn't stand in for once a box has moved.
        let logical_width = f32::from_bits(size.3);
        if restyled
            || (moved
                && self.auto_fit
                && (self.zoom != 1.0
                    || content_surface_width(&email.document, logical_width) > logical_width))
        {
            return None;
        }
        if self.auto_fit {
            self.fit_viewport = Some(fit);
        }
        if moved {
            return Some(size);
        }
        self.last_size = Some(size);
        None
    }

    /// Paint the tiles in view and the ones around it, in a reader of whole
    /// logical pixels.
    #[cfg(test)]
    pub fn render_cpu_if_needed(
        &mut self,
        width: u32,
        height: u32,
        scale: f32,
    ) -> Result<Option<RenderedEmail>, String> {
        self.render_cpu(width as f32, height as f32, scale, PaintExtent::Everything)
    }

    /// Paint what shows of a message scaled down whole to `width`, as a quote
    /// is in a composer: `height` logical pixels from `top` of it. How far
    /// down the message that reaches shows once it's laid out for the width.
    pub fn render_scaled_to_width(
        &mut self,
        top: f32,
        width: f32,
        height: f32,
        scale: f32,
    ) -> Result<Option<RenderedEmail>, String> {
        let mut rendered = None;
        for _ in 0..2 {
            let layout = (self.zoom, self.layout_width);
            let fit = width / self.layout_width.max(width);
            self.set_visible_region(top / fit, height / fit);
            rendered = self
                .render_cpu(width, height, scale, PaintExtent::Everything)?
                .or(rendered);
            if (self.zoom, self.layout_width) == layout {
                break;
            }
        }
        Ok(rendered)
    }

    /// Lay the message out if it needs that, and paint what is missing of it as
    /// far as `extent`. Returns the frame when it changed.
    pub(crate) fn render_cpu(
        &mut self,
        width: f32,
        height: f32,
        scale: f32,
        extent: PaintExtent,
    ) -> Result<Option<RenderedEmail>, String> {
        if self.backend.borrow().suspended {
            return Ok(None);
        }
        self.catch_up_with_device();
        // The idle step packs them again while the app is off the screen, so it
        // has to come even if there is nothing to paint.
        #[cfg(any(test, skia_window))]
        if self.unpack_tiles() {
            crate::memory::release_free_heap_when_idle();
        }
        let start = render_timings_enabled().then(Instant::now);
        let layouts = self.layout_count;
        let tiles = self.tile_count;
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            if self.email.is_some() {
                needed_width::check(width);
            }
            let fit = (width, height);
            let size = layout_size(width, height, scale, self.zoom);
            let full = layout_size(width, height, scale, 1.0);
            let measured = self
                .follow_height(size, fit)
                .or_else(|| self.fit_to_viewport(fit, full));
            self.render_cpu_inner(width, height, scale, measured, extent)
        })) {
            Ok(result) => result,
            Err(_) => {
                self.clear();
                self.notice =
                    Some("This message could not be rendered. Use the plain text view.".into());
                Err(self.notice.clone().unwrap())
            }
        };
        self.update_image_priorities();
        self.decode_shown_images();
        if self.tile_count != tiles {
            // Painting leaves the memory it freed with the allocator.
            crate::memory::release_free_heap_when_idle();
        }
        if let Some(start) = start
            && matches!(&result, Ok(Some(_)))
        {
            let tile_bytes: u64 = self
                .tiles
                .values()
                .map(|tile| {
                    let size = tile.image.size();
                    u64::from(size.width) * u64::from(size.height) * TILE_PIXEL_BYTES
                })
                .sum();
            eprintln!(
                "email cpu frame: total={:.2}ms layouts={} new_tiles={} retained_tile_bytes={tile_bytes}",
                start.elapsed().as_secs_f64() * 1000.0,
                self.layout_count - layouts,
                self.tile_count - tiles
            );
        }
        result
    }

    fn render_cpu_inner(
        &mut self,
        logical_width: f32,
        logical_height: f32,
        scale_factor: f32,
        measured: Option<(u32, u32, u32, u32, u32)>,
        extent: PaintExtent,
    ) -> Result<Option<RenderedEmail>, String> {
        let overscan = self.overscan();
        let settled = extent == PaintExtent::InView || self.is_settled();
        let _runtime = self
            .resource_runtime
            .as_ref()
            .map(tokio::runtime::Handle::enter);
        self.drain_updates();
        let Some(email) = self.email.as_mut() else {
            return Ok(None);
        };

        let size = layout_size(logical_width, logical_height, scale_factor, self.zoom);
        let scale_factor = f32::from_bits(size.2);
        let logical_width = f32::from_bits(size.3);
        set_tile_height(
            &mut self.tile_height,
            &mut self.tiles,
            &mut self.region_dirty,
            CPU_TILE_ROWS as f32 / scale_factor,
        );
        let needs_layout = self.dirty || self.last_size != Some(size);
        if !needs_layout && !self.paint_dirty && !self.region_dirty && settled {
            return Ok(None);
        }

        // On the live CPU path, keep selection out of the rasterized tiles so
        // the Slint overlay is the single source of selection highlights.
        let suspended_selection = if self.overlay_selection {
            self.selection_anchor.zip(self.selection_focus)
        } else {
            None
        };
        if suspended_selection.is_some() {
            email.document.clear_text_selection();
        }

        if self.paint_dirty {
            invalidate_selection_tiles(
                &email.document,
                &self.painted_marks,
                &mut self.tiles,
                self.tile_height,
            );
        }
        if needs_layout {
            let start = render_timings_enabled().then(Instant::now);
            let layout = if !self.dirty && measured == Some(size) {
                measure_email(email, size, self.zoom)
            } else {
                lay_out_email(email, size, self.zoom)
            };
            self.unit_order = details::inline_roots(&email.document);
            self.layout_count += 1;
            self.metadata_revision += 1;
            self.content_height = layout.content_height;
            self.layout_width = layout.width;
            if layout.limited {
                self.notice = Some(LIMITED_SURFACE.into());
            }
            if let Some(place) = self.reading_place.take() {
                place.keep(
                    &email.document,
                    self.zoom,
                    &mut self.visible_scroll_y,
                    &self.view_moved,
                );
            }
            self.tiles.clear();
            if let Some(start) = start {
                eprintln!(
                    "email layout + metadata: {:.2}ms",
                    start.elapsed().as_secs_f64() * 1000.0
                );
            }
        }

        let canvas_width = (self.layout_width / self.zoom).max(logical_width);
        let physical_width = device_pixels(canvas_width * scale_factor);
        let physical_height = (self.content_height * scale_factor).ceil().max(1.0) as u32;
        let range = |overscan| {
            desired_tile_range(
                self.visible_scroll_y,
                self.visible_height,
                self.content_height,
                self.tile_height,
                overscan,
            )
        };
        let (in_view, wanted) = (range(0), range(overscan));
        self.tiles.retain(|index, _| wanted.contains(index));
        // The view lets go of dropped tiles even when nothing takes their place.
        let dropped = self
            .shown_tiles
            .iter()
            .any(|index| !self.tiles.contains_key(index));
        let reach = match extent {
            PaintExtent::InView => in_view.clone(),
            PaintExtent::Everything | PaintExtent::ScrollStep => wanted,
        };
        let missing = reach
            .filter(|index| !self.tiles.contains_key(index))
            .collect();
        let started = Instant::now();
        let mut painted = 0;
        let mut backend = self.backend.borrow_mut();
        let backend = &mut *backend;
        for pass in tile_passes(missing, in_view.clone()) {
            // A layout or a new image replaces what shows, which can't be
            // blank until the next step.
            let replaces = pass
                .clone()
                .any(|index| in_view.contains(&index) && self.shown_tiles.contains(&index));
            if extent == PaintExtent::ScrollStep
                && painted > 0
                && !replaces
                && started.elapsed() >= SCROLL_STEP_BUDGET
            {
                continue;
            }
            let tiles = render_cpu_pass(
                &mut backend.cpu_painter,
                email,
                (canvas_width, physical_width),
                physical_height,
                pass,
                scale_factor,
            )?;
            painted += tiles.len();
            self.tiles.extend(tiles);
        }
        self.tile_count += painted as u64;

        self.last_size = Some(size);
        self.dirty = false;
        self.paint_dirty = false;
        self.painted_marks = PaintedMarks::of(&email.document);
        if let Some(((a, ai), (f, fi))) = suspended_selection {
            email.document.set_text_selection(a, ai, f, fi);
        }
        self.region_dirty = in_view
            .into_iter()
            .any(|index| !self.tiles.contains_key(&index));
        if self.overlay_selection && !needs_layout && painted == 0 && !dropped {
            return Ok(None);
        }
        self.shown_tiles = self.tiles.keys().copied().collect();
        Ok(Some(RenderedEmail {
            tiles: self.tiles.values().cloned().collect(),
            width: physical_width,
            height: physical_height,
            links: email.links.clone(),
        }))
    }

    #[cfg(feature = "gpu-renderer")]
    pub fn render_if_needed(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: f32,
        height: f32,
        scale: f32,
    ) -> Result<Option<RenderedEmail>, String> {
        if self.backend.borrow().suspended || self.email.is_none() {
            return Ok(None);
        }
        self.catch_up_with_device();
        let start = render_timings_enabled().then(Instant::now);
        let layouts = self.layout_count;
        let tiles = self.tile_count;
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.initialize_gpu(device, queue)?;
            let size = layout_size(width, height, scale, self.zoom);
            let full = layout_size(width, height, scale, 1.0);
            let fit = (width, height);
            let measured = self
                .follow_height(size, fit)
                .or_else(|| self.fit_to_viewport(fit, full));
            self.render_gpu_inner(device, queue, width, height, scale, measured)
        })) {
            Ok(result) => result,
            Err(_) => {
                self.clear();
                self.notice =
                    Some("This message could not be rendered. Use the plain text view.".into());
                Err(self.notice.clone().unwrap())
            }
        };
        if result.is_err() {
            self.refuse_gpu();
        }
        if let Some(start) = start
            && matches!(&result, Ok(Some(_)))
        {
            eprintln!(
                "email gpu frame: cpu_encode_submit={:.2}ms layouts={} new_tiles={}",
                start.elapsed().as_secs_f64() * 1000.0,
                self.layout_count - layouts,
                self.tile_count - tiles
            );
            queue.on_submitted_work_done(move || {
                eprintln!("email gpu queue completion callback: {:.2}ms (includes queue wait and polling)", start.elapsed().as_secs_f64() * 1000.0);
            });
        }
        self.update_image_priorities();
        self.decode_shown_images();
        if self.tile_count != tiles {
            crate::memory::release_free_heap_when_idle();
        }
        result
    }

    #[cfg(feature = "gpu-renderer")]
    fn render_gpu_inner(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        logical_width: f32,
        logical_height: f32,
        scale_factor: f32,
        measured: Option<(u32, u32, u32, u32, u32)>,
    ) -> Result<Option<RenderedEmail>, String> {
        let overscan = self.overscan();
        let settled = self.is_settled();
        self.drain_updates();
        let Some(email) = self.email.as_mut() else {
            return Ok(None);
        };

        let size = layout_size(logical_width, logical_height, scale_factor, self.zoom);
        let scale_factor = f32::from_bits(size.2);
        let logical_width = f32::from_bits(size.3);
        set_tile_height(
            &mut self.tile_height,
            &mut self.tiles,
            &mut self.region_dirty,
            GPU_TILE_ROWS as f32 / scale_factor,
        );
        let needs_layout = self.dirty || self.last_size != Some(size);
        if !needs_layout && !self.paint_dirty && !self.region_dirty && settled {
            return Ok(None);
        }
        let _runtime = self
            .resource_runtime
            .as_ref()
            .map(tokio::runtime::Handle::enter);
        if self.paint_dirty {
            invalidate_selection_tiles(
                &email.document,
                &self.painted_marks,
                &mut self.tiles,
                self.tile_height,
            );
        }
        if needs_layout {
            let layout = if !self.dirty && measured == Some(size) {
                measure_email(email, size, self.zoom)
            } else {
                lay_out_email(email, size, self.zoom)
            };
            self.unit_order = details::inline_roots(&email.document);
            self.layout_count += 1;
            self.metadata_revision += 1;
            self.content_height = layout.content_height;
            self.layout_width = layout.width;
            if layout.limited {
                self.notice = Some(LIMITED_SURFACE.into());
            }
            if let Some(place) = self.reading_place.take() {
                place.keep(
                    &email.document,
                    self.zoom,
                    &mut self.visible_scroll_y,
                    &self.view_moved,
                );
            }
            self.tiles.clear();
        }

        let canvas_width = (self.layout_width / self.zoom).max(logical_width);
        let physical_width = device_pixels(canvas_width * scale_factor);
        let physical_height = (self.content_height * scale_factor).ceil().max(1.0) as u32;

        let wanted = desired_tile_range(
            self.visible_scroll_y,
            self.visible_height,
            self.content_height,
            self.tile_height,
            overscan,
        );
        self.tiles.retain(|index, _| wanted.contains(index));
        let mut backend = self.backend.borrow_mut();
        let backend = &mut *backend;
        for index in wanted {
            if self.tiles.contains_key(&index) {
                continue;
            }
            let top = index * GPU_TILE_ROWS;
            let rows = physical_height.saturating_sub(top).clamp(1, GPU_TILE_ROWS);
            let limit = device.limits().max_texture_dimension_2d;
            if physical_width > limit || rows > limit {
                return Err(
                    "Email surface exceeds GPU limits. Use reader or plain text view.".into(),
                );
            }
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("flectar-mail-email-tile"),
                size: wgpu::Extent3d {
                    width: physical_width,
                    height: rows,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let texture_view = texture.create_view(&wgpu::TextureViewDescriptor::default());

            email.document.set_viewport_scroll(DomPoint {
                x: 0.0,
                y: f64::from(top) / f64::from(scale_factor),
            });
            let scene_start = render_timings_enabled().then(Instant::now);
            let mut painter = VelloScenePainter::new(&mut backend.scene);
            paint_scene_cached(
                &mut painter,
                &mut email.document,
                scale_factor as f64,
                physical_width,
                rows,
                0,
                0,
                &email.paint_cache,
            );
            email.document.set_viewport_scroll(DomPoint::ZERO);

            let scene_elapsed = scene_start.map(|start| start.elapsed());

            let render_result = backend
                .renderer
                .as_mut()
                .ok_or_else(|| "Vello renderer was not initialized".to_owned())?
                .render_to_texture(
                    device,
                    queue,
                    &backend.scene,
                    &texture_view,
                    &vello::RenderParams {
                        base_color: email.appearance.colors.canvas(),
                        width: physical_width,
                        height: rows,
                        antialiasing_method: vello::AaConfig::Area,
                    },
                );
            if let (Some(start), Some(scene_elapsed)) = (scene_start, scene_elapsed) {
                eprintln!(
                    "email gpu tile {index}: scene={:.2}ms submit_cpu={:.2}ms",
                    scene_elapsed.as_secs_f64() * 1000.0,
                    start.elapsed().saturating_sub(scene_elapsed).as_secs_f64() * 1000.0
                );
            }
            backend.scene.reset();
            if let Err(error) = render_result {
                backend.renderer = None;
                return Err(format!("could not render email tile with Vello: {error:?}"));
            }
            let image = slint::Image::try_from(texture)
                .map_err(|error| format!("could not import email tile into Slint: {error}"))?;
            let to_width = scale_factor * canvas_width;
            self.tile_count += 1;
            self.tiles.insert(
                index,
                RenderedEmailTile {
                    image,
                    y: top as f32 / to_width,
                    height: rows as f32 / to_width,
                    #[cfg(any(test, skia_window))]
                    packed: None,
                },
            );
        }
        self.last_size = Some(size);
        self.dirty = false;
        self.paint_dirty = false;
        self.painted_marks = PaintedMarks::of(&email.document);
        self.region_dirty = false;

        Ok(Some(RenderedEmail {
            tiles: self.tiles.values().cloned().collect(),
            width: physical_width,
            height: physical_height,
            links: email.links.clone(),
        }))
    }
}

fn slint_key_to_blitz_key(text: &str) -> (Key, Option<SmolStr>) {
    let key = match text.chars().next() {
        Some('\u{0008}') => NamedKey::Backspace,
        Some('\u{0009}') => NamedKey::Tab,
        Some('\u{000a}') => NamedKey::Enter,
        Some('\u{001b}') => NamedKey::Escape,
        Some('\u{007f}') => NamedKey::Delete,
        Some('\u{0010}') => NamedKey::Shift,
        Some('\u{0011}') => NamedKey::Control,
        Some('\u{0012}') => NamedKey::Alt,
        Some('\u{0017}') | Some('\u{0018}') => NamedKey::Meta,
        Some('\u{f700}') => NamedKey::ArrowUp,
        Some('\u{f701}') => NamedKey::ArrowDown,
        Some('\u{f702}') => NamedKey::ArrowLeft,
        Some('\u{f703}') => NamedKey::ArrowRight,
        Some('\u{f729}') => NamedKey::Home,
        Some('\u{f72b}') => NamedKey::End,
        Some('\u{f72c}') => NamedKey::PageUp,
        Some('\u{f72d}') => NamedKey::PageDown,
        _ => return (Key::Character(text.to_owned()), Some(text.into())),
    };
    (Key::Named(key), None)
}

#[cfg(test)]
pub fn render_prepared_cpu(
    email: &mut PreparedEmail,
    logical_width: u32,
    logical_height: u32,
    scale_factor: f32,
) -> Result<RenderedEmail, String> {
    let scale_factor = scale_factor.max(1.0);
    let physical_width = ((logical_width.max(1) as f32) * scale_factor).ceil() as u32;
    let physical_height = ((logical_height.max(1) as f32) * scale_factor).ceil() as u32;
    email.document.set_viewport(Viewport::new(
        physical_width,
        physical_height,
        scale_factor,
        email.appearance.colors.scheme(),
    ));
    email.appearance.resolve(&mut email.document);
    email.paint_cache.clear();
    email.links = collect_email_links(&email.document, logical_width.max(1) as f32);
    let rendered_height = content_surface_height(&email.document);
    let rendered_physical_height = (rendered_height * scale_factor).ceil().max(1.0) as u32;
    let mut tiles = Vec::new();
    for first in
        (0..rendered_physical_height.div_ceil(CPU_TILE_ROWS)).step_by(CPU_TILES_PER_PASS as usize)
    {
        let last = first + CPU_TILES_PER_PASS - 1;
        let pass = render_cpu_pass(
            &mut None,
            email,
            (logical_width.max(1) as f32, physical_width),
            rendered_physical_height,
            first..=last,
            scale_factor,
        )?;
        tiles.extend(pass.into_iter().map(|(_, tile)| tile));
    }

    Ok(RenderedEmail {
        tiles,
        width: physical_width,
        height: rendered_physical_height,
        links: email.links.clone(),
    })
}

/// Paint neighbouring tiles of a message in one pass. `width` is its surface's
/// width in document and in device pixels, and `height` the surface's height in
/// device pixels.
fn render_cpu_pass(
    painter: &mut Option<CpuPainter>,
    email: &mut PreparedEmail,
    (logical_width, width): (f32, u32),
    height: u32,
    tiles: std::ops::RangeInclusive<u32>,
    scale_factor: f32,
) -> Result<Vec<(u32, RenderedEmailTile)>, String> {
    let top = tiles.start() * CPU_TILE_ROWS;
    let rows = height
        .min((tiles.end() + 1) * CPU_TILE_ROWS)
        .saturating_sub(top)
        .max(1);
    if width > 16384 || rows > 8192 {
        return Err("Email surface exceeds rendering limits".into());
    }
    let mut rgba = vec![0; width as usize * rows as usize * 4];
    let CpuPainter {
        renderer,
        size,
        emoji,
    } = painter.get_or_insert_with(|| CpuPainter {
        renderer: VelloCpuImageRenderer::with_image_cache_config(
            width,
            rows,
            ImageCacheConfig {
                max_bytes: 8 * 1024 * 1024,
                max_age: 8,
                prune_interval: 1,
            },
        ),
        size: (width, rows),
        emoji: Default::default(),
    });
    if *size != (width, rows) {
        // Resizing preserves prepared glyphs and converted images. Replacing
        // the renderer threw both away for the final, shorter tile.
        renderer.resize(width, rows);
        *size = (width, rows);
    }
    renderer.reset();
    emoji.begin_paint(width, rows);
    let start = render_timings_enabled().then(Instant::now);
    let mut scene_time = Duration::ZERO;

    // Tiles start on whole device pixels, so the message is painted the same
    // whichever tiles share a pass.
    email.document.set_viewport_scroll(DomPoint {
        x: 0.0,
        y: f64::from(top) / f64::from(scale_factor),
    });
    renderer.render(
        |scene| {
            let mut scene = cpu_scene::CpuScene(scene, emoji);
            paint_canvas(&mut scene, email.appearance.colors.canvas(), width, rows);
            paint_scene_cached(
                &mut scene,
                &mut email.document,
                scale_factor as f64,
                width,
                rows,
                0,
                0,
                &email.paint_cache,
            );
            if let Some(start) = start {
                scene_time = start.elapsed();
            }
        },
        &mut rgba,
    );
    emoji.end_paint();
    email.document.set_viewport_scroll(DomPoint::ZERO);
    let rendered = start.map(|start| start.elapsed());

    let stride = width as usize * 4;
    let mut painted = Vec::with_capacity(CPU_TILES_PER_PASS as usize);
    for (index, rgba) in tiles
        .clone()
        .zip(rgba.chunks(stride * CPU_TILE_ROWS as usize))
    {
        let rows = (rgba.len() / stride) as u32;
        let to_width = scale_factor * logical_width;
        painted.push((
            index,
            RenderedEmailTile {
                image: tile_image(rgba, width, rows),
                y: (index * CPU_TILE_ROWS) as f32 / to_width,
                height: rows as f32 / to_width,
                #[cfg(any(test, skia_window))]
                packed: None,
            },
        ));
    }
    if let (Some(start), Some(rendered)) = (start, rendered) {
        eprintln!(
            "email tiles {tiles:?}: scene+encode={:.2}ms raster+cache={:.2}ms copy={:.2}ms",
            scene_time.as_secs_f64() * 1000.0,
            rendered.saturating_sub(scene_time).as_secs_f64() * 1000.0,
            start.elapsed().saturating_sub(rendered).as_secs_f64() * 1000.0
        );
    }
    Ok(painted)
}

/// What the tiles show of the selection and of highlighted text, so that a
/// change repaints only the tiles it reaches.
#[derive(Default)]
struct PaintedMarks {
    selection: Vec<(NodeId, usize, usize)>,
    /// The inline root the selection ends in, which is the one without a
    /// selected line break at its end.
    selection_end: Option<NodeId>,
    highlights: Vec<blitz_dom::TextHighlight>,
}

impl PaintedMarks {
    fn of(document: &HtmlDocument) -> Self {
        let (selection, selection_end) = document.get_text_selection_ranges_and_end();
        Self {
            selection,
            selection_end,
            highlights: document.text_highlights().to_vec(),
        }
    }
}

fn invalidate_selection_tiles(
    document: &HtmlDocument,
    previous: &PaintedMarks,
    tiles: &mut BTreeMap<u32, RenderedEmailTile>,
    tile_height: f32,
) {
    let current = PaintedMarks::of(document);
    let ends = if current.selection_end == previous.selection_end {
        Vec::new()
    } else {
        [current.selection_end, previous.selection_end]
            .into_iter()
            .flatten()
            .collect()
    };
    let changed = previous
        .selection
        .iter()
        .filter(|r| !current.selection.contains(r))
        .chain(
            current
                .selection
                .iter()
                .filter(|r| !previous.selection.contains(r)),
        )
        .map(|&(id, _, _)| id)
        .chain(ends)
        .chain(
            previous
                .highlights
                .iter()
                .filter(|h| !current.highlights.contains(h))
                .chain(
                    current
                        .highlights
                        .iter()
                        .filter(|h| !previous.highlights.contains(h)),
                )
                .map(|highlight| highlight.node),
        )
        .collect::<Vec<_>>();
    for id in changed {
        let Some(node) = document.get_node(id) else {
            tiles.clear();
            return;
        };
        let y = node.absolute_position(0.0, 0.0).y;
        let end = y + node.final_layout().size.height;
        tiles.retain(|index, _| {
            let top = *index as f32 * tile_height;
            top + tile_height < y || top > end
        });
    }
}

/// Images the reader won't load, such as blocked remote images and ones past
/// its limits or failing to load, are failed in the document, which lays them
/// out with their alt text, as browsers lay out an image they can't show.
fn fail_unavailable_images(document: &mut BaseDocument, ledger: &crate::remote::ResourceLedger) {
    use crate::remote::ResourceState;
    let id = document.id();
    let unavailable: Vec<String> = {
        let states = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        document
            .pending_image_urls()
            .filter(|url| {
                matches!(
                    states.get(&crate::remote::resource_key(id, url)),
                    Some(ResourceState::Blocked | ResourceState::Limited | ResourceState::Failed)
                )
            })
            .map(str::to_owned)
            .collect()
    };
    for url in unavailable {
        document.fail_image(&url);
    }
}

fn drain_email_updates(
    email: &mut PreparedEmail,
    ledger: &crate::remote::ResourceLedger,
    dirty: &mut bool,
    region_dirty: &mut bool,
    tiles: &mut BTreeMap<u32, RenderedEmailTile>,
    metadata_revision: &mut u64,
    tile_height: f32,
) -> bool {
    fail_unavailable_images(&mut email.document, ledger);
    let updates = email.document.drain_pending_updates();
    *dirty |= updates.layout;
    if updates.changed {
        *metadata_revision += 1;
    }
    if updates.layout {
        return true;
    }
    for id in updates.paint_nodes {
        let Some(node) = email.document.get_node(id) else {
            continue;
        };
        // Transforms, masks and filters can affect pixels beyond the image box.
        // Fall back to repainting cached tiles, while still retaining layout.
        let mut ancestor = Some(id);
        let mut bounded = true;
        let mut hidden = false;
        while let Some(id) = ancestor {
            if details::hidden_by_closed_section(&email.document, id) {
                hidden = true;
                break;
            }
            let Some(node) = email.document.get_node(id) else {
                break;
            };
            if node.try_stylo_element_data().is_some()
                && (node.transform().is_some()
                    || node
                        .element_data()
                        .is_some_and(|element| element.mask_images.iter().any(Option::is_some))
                    || node.primary_styles().is_some_and(|style| {
                        let effects = style.get_effects();
                        !effects.filter.0.is_empty() || !effects.backdrop_filter.0.is_empty()
                    }))
            {
                bounded = false;
                break;
            }
            ancestor = node.parent;
        }
        if hidden {
            continue;
        }
        if !bounded {
            tiles.clear();
            *region_dirty = true;
            break;
        }
        let origin = node.absolute_position(0.0, 0.0).y;
        let overflow = node.scrollable_overflow();
        let y = origin + (overflow.y0 as f32).min(0.0);
        let bottom = origin + node.final_layout().size.height.max(overflow.y1 as f32);
        if !y.is_finite() || !bottom.is_finite() {
            tiles.clear();
            *region_dirty = true;
            break;
        }
        let before = tiles.len();
        tiles.retain(|index, _| {
            let top = *index as f32 * tile_height;
            top + tile_height < y - 1.0 || top > bottom + 1.0
        });
        *region_dirty |= before != tiles.len();
    }
    updates.changed
}

/// Tiles cut at another height no longer line up with the tile grid.
fn set_tile_height(
    current: &mut f32,
    tiles: &mut BTreeMap<u32, RenderedEmailTile>,
    region_dirty: &mut bool,
    tile_height: f32,
) {
    if *current != tile_height {
        *current = tile_height;
        tiles.clear();
        *region_dirty = true;
    }
}

pub(crate) fn desired_tile_range(
    scroll_y: f32,
    viewport_height: f32,
    content_height: f32,
    tile_height: f32,
    overscan: u32,
) -> std::ops::RangeInclusive<u32> {
    let last = ((content_height.max(1.0) / tile_height).ceil() as u32).saturating_sub(1);
    let first_visible = (scroll_y.max(0.0) / tile_height).floor() as u32;
    let last_visible = (((scroll_y.max(0.0) + viewport_height.max(1.0)) / tile_height).ceil()
        as u32)
        .saturating_sub(1);
    let first = first_visible.saturating_sub(overscan).min(last);
    let end = last_visible.saturating_add(overscan).min(last);
    first..=end.max(first)
}

/// The passes to paint `missing` tiles in, each of neighbours. What shows comes
/// first, and a pass with room to spare takes in a tile around it.
fn tile_passes(
    mut missing: BTreeSet<u32>,
    in_view: std::ops::RangeInclusive<u32>,
) -> Vec<std::ops::RangeInclusive<u32>> {
    let order: Vec<u32> = in_view.chain(missing.iter().copied()).collect();
    let mut passes = Vec::new();
    for index in order {
        if !missing.remove(&index) {
            continue;
        }
        let (mut first, mut last) = (index, index);
        while last - first + 1 < CPU_TILES_PER_PASS {
            if missing.remove(&(last + 1)) {
                last += 1;
            } else if first > 0 && missing.remove(&(first - 1)) {
                first -= 1;
            } else {
                break;
            }
        }
        passes.push(first..=last);
    }
    passes
}

/// Find the bottom-most real document box after Blitz has resolved layout.
///
/// The html/body boxes stretch to the visible viewport, so counting them would
/// add empty space to short messages. Descendant boxes retain the real content
/// extent; that extent determines the scroll range and tile count. Remote
/// resources invalidate the layout and recalculate this bound when their
/// intrinsic dimensions arrive.
/// What laying a message out again tells the renderer.
struct LaidOut {
    content_height: f32,
    width: f32,
    /// The message is larger than its surface may be.
    limited: bool,
}

/// The size a message is laid out at for a reader `width` by `height` logical
/// pixels at `scale`: its physical width and height, the scale with the zoom,
/// and its logical width and height, as bits. A reader's size and a zoom may
/// both leave a fraction of a pixel. Rounding it here would paint the message
/// at another size than it shows at, and rows of its pixels would go missing.
fn layout_size(width: f32, height: f32, scale: f32, zoom: f32) -> (u32, u32, u32, u32, u32) {
    let logical_width = (width / zoom).max(1.0);
    let logical_height = (height / zoom).max(1.0);
    let scale = scale.clamp(0.5, 4.0) * zoom;
    (
        device_pixels(logical_width * scale),
        device_pixels(logical_height * scale),
        scale.to_bits(),
        logical_width.to_bits(),
        logical_height.to_bits(),
    )
}

/// `layout_size` for a reader that hasn't said how large it is.
fn initial_layout_size() -> (u32, u32, u32, u32, u32) {
    layout_size(INITIAL_WIDTH as f32, INITIAL_HEIGHT as f32, 1.0, 1.0)
}

/// The whole pixels that hold `length`. Dividing by a zoom and multiplying by
/// it again can end a hair above a whole number, which isn't one pixel more.
fn device_pixels(length: f32) -> u32 {
    let whole = length.round();
    if (length - whole).abs() < 0.01 {
        whole as u32
    } else {
        length.ceil() as u32
    }
}

/// Lay a message out again at `size`, the renderer's `last_size`, after the
/// viewport, the appearance or the message's own content changed.
fn lay_out_email(email: &mut PreparedEmail, size: (u32, u32, u32, u32, u32), zoom: f32) -> LaidOut {
    resolve_email(email, size);
    measure_email(email, size, zoom)
}

/// Have Blitz style a message and lay it out at `size`.
fn resolve_email(email: &mut PreparedEmail, size: (u32, u32, u32, u32, u32)) {
    let (physical_width, physical_height, scale_factor, _, _) = size;
    email.document.set_viewport(Viewport::new(
        physical_width,
        physical_height,
        f32::from_bits(scale_factor),
        email.appearance.colors.scheme(),
    ));
    email.appearance.resolve(&mut email.document);
    email.paint_cache.clear();
}

/// Measure a message Blitz has laid out at `size`: its links and the
/// surface it takes.
fn measure_email(email: &mut PreparedEmail, size: (u32, u32, u32, u32, u32), zoom: f32) -> LaidOut {
    let logical_width = f32::from_bits(size.3);
    email.paint_cache.clear();
    email.links = collect_email_links(&email.document, logical_width.max(1.0));
    let content_height = content_surface_height(&email.document);
    let width = content_surface_width(&email.document, logical_width) * zoom;
    LaidOut {
        content_height,
        width,
        limited: content_height >= MAX_EMAIL_SURFACE_HEIGHT || width / zoom >= 4096.0,
    }
}

fn content_surface_width(document: &HtmlDocument, viewport: f32) -> f32 {
    // The page is a whole number of device pixels wide, which at a fractional
    // scale can be a little more than the viewport. Its boxes end on whole
    // device pixels, so one that is wider than the page is so by at least one.
    let page = document.viewport();
    let page = (page.window_size.0 as f32 + 0.5) / page.scale();
    let mut width = viewport;
    // Only laid out boxes count. A section closed again keeps the geometry its
    // content had while open, and the document's own children still reach it.
    for node in layout_nodes(document)
        .into_iter()
        .filter_map(|id| document.get_node(id))
    {
        if node.try_stylo_element_data().is_some() && visible(node) {
            let layout = node.final_layout();
            let right = node.absolute_position(0.0, 0.0).x
                + layout.size.width.max(layout.scrollable_overflow_rect.right);
            if right.is_finite() && right > page {
                width = width.max(right);
            }
        }
    }
    width.clamp(viewport, viewport.max(4096.0))
}

/// The nodes Blitz laid out, in document order. Unlike `Document::visit`,
/// which follows the document's own children, this takes the anonymous blocks
/// that hold text next to a block, whose boxes and lines count as much as an
/// element's (#454).
fn layout_nodes(document: &BaseDocument) -> Vec<NodeId> {
    let mut nodes = Vec::new();
    let mut pending = vec![document.root_node().id];
    while let Some(id) = pending.pop() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        nodes.push(id);
        if let Some(children) = node.layout_children.borrow().as_deref() {
            pending.extend(children.iter().rev().copied());
        }
    }
    nodes
}

/// Which computed style each element has. Blitz gives an element a new style
/// object whenever it styles it again.
fn style_identity(document: &HtmlDocument) -> u64 {
    let mut hasher = DefaultHasher::new();
    document.visit(|id, node| {
        if let Some(style) = node.primary_styles() {
            id.hash(&mut hasher);
            std::ptr::from_ref(&**style).hash(&mut hasher);
        }
    });
    hasher.finish()
}

/// Where each box of a laid-out message is, and how its lines break.
fn layout_geometry(document: &HtmlDocument) -> u64 {
    let mut hasher = DefaultHasher::new();
    for node in layout_nodes(document)
        .into_iter()
        .filter_map(|id| document.get_node(id))
    {
        node.id.hash(&mut hasher);
        // As in `content_bottom`, only these nodes have boxes of their own.
        if node.try_stylo_element_data().is_none() {
            continue;
        }
        let layout = node.final_layout();
        for value in [
            layout.location.x,
            layout.location.y,
            layout.size.width,
            layout.size.height,
            layout.scrollable_overflow_rect.left,
            layout.scrollable_overflow_rect.right,
            layout.scrollable_overflow_rect.top,
            layout.scrollable_overflow_rect.bottom,
            layout.scrollbar_size.width,
            layout.scrollbar_size.height,
            layout.border.left,
            layout.border.right,
            layout.border.top,
            layout.border.bottom,
            layout.padding.left,
            layout.padding.right,
            layout.padding.top,
            layout.padding.bottom,
        ] {
            value.to_bits().hash(&mut hasher);
        }
        if let Some(text) = node
            .element_data()
            .and_then(|element| element.inline_layout_data.as_deref())
        {
            text.layout.width().to_bits().hash(&mut hasher);
            text.layout.height().to_bits().hash(&mut hasher);
            text.layout.len().hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn content_surface_height(document: &HtmlDocument) -> f32 {
    (content_bottom(document) + EMAIL_SURFACE_BOTTOM_PAD)
        .clamp(MIN_EMAIL_SURFACE_HEIGHT, MAX_EMAIL_SURFACE_HEIGHT)
}

/// Where the document's content ends, in CSS pixels from its top.
fn content_bottom(document: &HtmlDocument) -> f32 {
    let mut content_bottom = 0.0_f32;

    for node in layout_nodes(document)
        .into_iter()
        .filter_map(|id| document.get_node(id))
    {
        // Blitz stores box geometry only on document, element, and
        // anonymous-block nodes. Text and comment nodes are represented by
        // their parent's inline layout and must not be queried directly.
        if node.try_stylo_element_data().is_none() || !visible(node) {
            continue;
        }
        let is_viewport_box = node.data.is_element_with_tag_name(&local_name!("html"))
            || node.data.is_element_with_tag_name(&local_name!("body"));
        let layout = node.final_layout();
        let origin = node.absolute_position(0.0, 0.0);

        if !is_viewport_box && layout.size.height.is_finite() && origin.y.is_finite() {
            content_bottom = content_bottom
                .max(origin.y + layout.size.height.max(0.0) + layout.margin.bottom.max(0.0));
        }

        // Text directly inside body/html is represented by inline layout data
        // on the viewport box rather than by a separate child element.
        if let Some(inline) = node
            .element_data()
            .and_then(|element| element.inline_layout_data.as_deref())
        {
            let inline_origin = origin.y + layout.border.top + layout.padding.top;
            for line in inline.layout.lines() {
                content_bottom = content_bottom.max(
                    inline_origin + line.metrics().block_max_coord.max(0.0) / inline.layout.scale(),
                );
            }
        }
    }

    content_bottom
}

/// Fill a tile with the colour of the message's canvas. Blitz leaves what the
/// message's own boxes don't cover unpainted, while a tile shows an opaque
/// browser canvas.
fn paint_canvas(
    scene: &mut impl PaintScene,
    canvas: blitz_dom::util::Color,
    width: u32,
    height: u32,
) {
    scene.fill(
        peniko::Fill::NonZero,
        kurbo::Affine::IDENTITY,
        canvas.with_alpha(1.0),
        None,
        &kurbo::Rect::new(0.0, 0.0, width.into(), height.into()),
    );
}

/// What a pixel of [`tile_image`] takes.
const TILE_PIXEL_BYTES: u64 = if cfg!(skia_window) { 4 } else { 3 };

/// Painted pixels as Slint draws them. Skia would copy an RGB image to RGBA and
/// keep both, while it shares this one, and finds it opaque. Where the window
/// is drawn on the CPU its pixels are packed while it rests.
fn tile_image(rgba: &[u8], width: u32, height: u32) -> slint::Image {
    if cfg!(skia_window) {
        return slint::Image::from_rgba8_premultiplied(opaque_rgba(rgba, width, height));
    }
    let pixels = opaque_pixels(rgba, width, height);
    #[cfg(desktop)]
    let image = crate::packed_tiles::image(pixels);
    #[cfg(not(desktop))]
    let image = slint::Image::from_rgb8(pixels);
    image
}

/// Painted pixels with an opaque alpha. Under text and pictures the painter
/// can leave a little less, and one such pixel makes Skia blend the whole
/// tile. Their colors are those of [`opaque_pixels`].
fn opaque_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    let mut opaque = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
    let pixels = opaque.make_mut_slice().iter_mut();
    for (out, &[r, g, b, _]) in pixels.zip(rgba.as_chunks::<4>().0) {
        *out = slint::Rgba8Pixel { r, g, b, a: 255 };
    }
    opaque
}

/// Painted pixels without their alpha, which is opaque over `paint_canvas`: a
/// quarter of a tile's memory. Slint draws RGB images as they are, and keeps
/// its own opaque decoded images in this format.
fn opaque_pixels(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> slint::SharedPixelBuffer<slint::Rgb8Pixel> {
    let mut rgb = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(width, height);
    without_alpha::copy(
        rgb.make_mut_bytes().as_chunks_mut::<3>().0,
        rgba.as_chunks::<4>().0,
    );
    rgb
}

/// Parse sanitized email HTML into a retained Blitz DOM. The DOM is painted
/// later by `GpuEmailRenderer` after Slint exposes its WGPU device and queue.
#[cfg(test)]
pub fn prepare_email_html(html: &str) -> Result<PreparedEmail, String> {
    prepare_email_html_with_provider(html, None)
}

/// Build the Parley `FontContext` used for email bodies.
///
/// On macOS, fontique maps the "sans-serif" generic family to "Helvetica".
/// But macOS's own `Helvetica.ttc` (distinct from `HelveticaNeue.ttc`)
/// digitizes "|" sitting flush on the baseline instead of dipping below it
/// like every other tested family — confirmed directly against CoreText, so
/// it's a property of that font file, not a bug in our stack. It renders
/// squashed, reading as "l". Prefer "Helvetica Neue" for the generic family
/// when it's installed: same type family, unaffected glyph.
///
/// The `FontContext`/`Collection`/`BULLET_FONT` bootstrap below mirrors the
/// default-construction branch in `BaseDocument::new`
/// (`crates/blitz-dom/src/document.rs`, the `unwrap_or_else` when
/// `DocumentConfig.font_ctx` is `None`) — that crate is a vendored fork
/// wholesale-replaced on updates, so the logic can't be shared by extracting
/// a helper there. Keep the two in sync by hand if either changes.
fn build_email_font_ctx() -> parley::FontContext {
    thread_local! {
        static FONTS: std::cell::RefCell<Box<EmailFontCtx>> = std::cell::RefCell::new(Box::new(
            create_email_font_ctx_with_han_fallback(!cfg!(target_arch = "wasm32")),
        ));
    }
    FONTS.with(|fonts| {
        let EmailFontCtx { font_ctx, han } = &mut **fonts.borrow_mut();
        if let Some(han) = han {
            han.follow(&mut font_ctx.collection);
        }
        font_ctx.clone()
    })
}

/// The system's fonts as the UI looked them up. Without it, as in a process
/// that has no UI, message text looks them up itself.
static SYSTEM_FONTS: std::sync::OnceLock<SystemFonts> = std::sync::OnceLock::new();

struct SystemFonts {
    collection: parley::fontique::Collection,
    han: crate::han_fallback::HanFonts,
}

/// Let message text use the system fonts of `ui`, the UI's collection. Another
/// lookup takes milliseconds of the first message, and the system's font
/// configuration would stay in memory twice. `han` is what
/// [`HanFonts::of_system`](crate::han_fallback::HanFonts::of_system) found.
pub(crate) fn share_system_fonts(
    ui: &parley::fontique::Collection,
    han: crate::han_fallback::HanFonts,
) {
    let _ = SYSTEM_FONTS.set(SystemFonts {
        collection: ui.with_same_system_fonts(),
        han,
    });
}

/// Have the system sort its fonts for the generic families that messages use
/// and the UI doesn't. Fontconfig takes 1 to 2 ms for each with a few hundred
/// fonts, which the first message would wait for.
#[cfg(linux_desktop)]
pub(crate) fn prepare_message_fonts() {
    use parley::fontique::GenericFamily;

    let Some(system) = SYSTEM_FONTS.get() else {
        return;
    };
    let mut fonts = system.collection.clone();
    // Without the thread the first message waits for it.
    let _ = std::thread::Builder::new()
        .name("message-fonts".into())
        .spawn(move || {
            for family in [GenericFamily::Monospace, GenericFamily::Serif] {
                fonts.generic_families(family).next();
            }
        });
}

/// The fonts that a message can name, where the UI looked them up. None as well
/// where the platform hands over more of them.
fn named_fonts() -> Option<parley::fontique::Collection> {
    let mut fonts = SYSTEM_FONTS.get()?.collection.clone();
    if crate::platform::email_fonts().is_some() {
        return None;
    }
    let bullets = parley::fontique::Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _);
    fonts.register_fonts(bullets, None);
    Some(fonts)
}

/// The email `FontContext` and, with system fonts, its Han fallback, which
/// follows the UI language.
struct EmailFontCtx {
    font_ctx: parley::FontContext,
    han: Option<crate::han_fallback::HanFallback>,
}

/// For working out styles alone, which takes no font.
fn font_context_without_system_fonts() -> parley::FontContext {
    parley::FontContext {
        source_cache: parley::fontique::SourceCache::new_shared(),
        collection: parley::fontique::Collection::new(parley::fontique::CollectionOptions {
            shared: false,
            system_fonts: false,
        }),
    }
}

#[cfg(test)]
fn create_email_font_ctx_with_system_fonts(system_fonts: bool) -> parley::FontContext {
    create_email_font_ctx_with_han_fallback(system_fonts).font_ctx
}

fn create_email_font_ctx_with_han_fallback(system_fonts: bool) -> EmailFontCtx {
    use parley::fontique::{
        Blob, Collection, CollectionOptions, FallbackKey, GenericFamily, Script, SourceCache,
    };

    let shared = SYSTEM_FONTS.get().filter(|_| system_fonts);
    let mut font_ctx = parley::FontContext {
        source_cache: SourceCache::new_shared(),
        collection: match shared {
            Some(fonts) => fonts.collection.clone(),
            None => Collection::new(CollectionOptions {
                shared: false,
                system_fonts,
            }),
        },
    };
    // Ask for each CJK language's family before anything else queries the
    // Han fallback; installed below, after the platform faces.
    let han_fonts = system_fonts.then(|| match shared {
        Some(fonts) => fonts.han.share_with(&mut font_ctx.collection),
        None => crate::han_fallback::HanFonts::discover(&mut font_ctx.collection),
    });
    font_ctx
        .collection
        .register_fonts(Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _), None);

    // Platforms without Fontconfig hand their system fonts over through the
    // platform layer; the system collection above cannot find a font there.
    // Extend the Han fallback with those faces so CJK mail content renders
    // instead of missing glyphs. The host's UI applies the same policy.
    if let Some(fonts) = crate::platform::email_fonts() {
        font_ctx.collection.load_fonts_from_paths([fonts.dir]);
        let names: Vec<String> = font_ctx
            .collection
            .family_names()
            .map(|name| name.to_string())
            .collect();
        let mut han_families = Vec::new();
        for fragment in fonts.han_families {
            for name in &names {
                if name.contains(fragment)
                    && let Some(id) = font_ctx.collection.family_id(name)
                    && !han_families.contains(&id)
                {
                    han_families.push(id);
                }
            }
            if !han_families.is_empty() {
                break;
            }
        }
        if !han_families.is_empty() {
            let key = FallbackKey::new(Script::from_bytes(*b"Hani"), None);
            let mut fallbacks: Vec<_> = font_ctx.collection.fallback_families(key).collect();
            for family in han_families {
                if !fallbacks.contains(&family) {
                    fallbacks.push(family);
                }
            }
            font_ctx
                .collection
                .set_fallbacks(key, fallbacks.into_iter());
        }

        // The same empty-Fontconfig problem affects every non-Latin script in
        // mail content, not only Han. Give fontique the system families for
        // the other scripts as well; the platform directory is the only source
        // of these faces.
        let all_families: Vec<_> = names
            .iter()
            .filter_map(|name| font_ctx.collection.family_id(name))
            .collect();
        for script in fonts.fallback_scripts {
            let key = FallbackKey::new(Script::from_bytes(*script), None);
            let mut fallbacks: Vec<_> = font_ctx.collection.fallback_families(key).collect();
            for family in &all_families {
                if !fallbacks.contains(family) {
                    fallbacks.push(*family);
                }
            }
            font_ctx
                .collection
                .set_fallbacks(key, fallbacks.into_iter());
        }
    }

    // Keep the host's preferred sans-serif families, then use the font that is
    // already bundled for the composer as the guaranteed final fallback.
    let bundled_sans = font_ctx
        .collection
        .register_fonts(
            Blob::new(Arc::new(crate::compose_editor::UI_FONT_DATA) as _),
            None,
        )
        .first()
        .map(|(family, _)| *family)
        .expect("bundled UI font must be valid");
    let mut sans_families: Vec<_> = font_ctx
        .collection
        .generic_families(GenericFamily::SansSerif)
        .collect();

    if let Some(helvetica_neue) = font_ctx.collection.family_id("Helvetica Neue") {
        sans_families.retain(|family| *family != helvetica_neue);
        sans_families.insert(0, helvetica_neue);
    }
    sans_families.retain(|family| *family != bundled_sans);
    sans_families.push(bundled_sans);
    font_ctx
        .collection
        .set_generic_families(GenericFamily::SansSerif, sans_families.into_iter());

    // `pre`, `code`, `kbd` and `samp` are plain `monospace`, as in browsers,
    // which then size them at 13px where text is 16px; a named family would
    // keep them at 16px. The generic family prefers these fonts instead.
    let mut mono_families: Vec<_> = ["DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono"]
        .into_iter()
        .filter_map(|name| font_ctx.collection.family_id(name))
        .collect();
    for family in font_ctx
        .collection
        .generic_families(GenericFamily::Monospace)
    {
        if !mono_families.contains(&family) {
            mono_families.push(family);
        }
    }
    font_ctx
        .collection
        .set_generic_families(GenericFamily::Monospace, mono_families.into_iter());

    let symbols = crate::emoji_font::symbols(&mut font_ctx.collection);
    fall_back_to(&mut font_ctx.collection, bundled_sans, symbols);

    let han = han_fonts.map(|fonts| {
        crate::han_fallback::HanFallback::install_discovered(fonts, &mut font_ctx.collection)
    });
    let last = crate::emoji_font::last_symbols(&mut font_ctx.collection);
    if !last.is_empty() {
        crate::emoji_font::ask_last(&mut font_ctx.collection, last);
    }
    EmailFontCtx { font_ctx, han }
}

/// Runs with only an unavailable named family resolve through script
/// fallback. Cover Latin plus Common, which contains digits and punctuation,
/// with the bundled font, and what that lacks with the system's font for `symbols`.
fn fall_back_to(
    fonts: &mut parley::fontique::Collection,
    bundled_sans: parley::fontique::FamilyId,
    symbols: Option<parley::fontique::FamilyId>,
) {
    use parley::fontique::{FallbackKey, Script};

    for script in [*b"Latn", *b"Zyyy"] {
        let key = FallbackKey::new(Script::from_bytes(script), None);
        let mut fallbacks: Vec<_> = fonts.fallback_families(key).collect();
        fallbacks.retain(|family| *family != bundled_sans);
        fallbacks.push(bundled_sans);
        fallbacks.extend(symbols);
        fonts.set_fallbacks(key, fallbacks.into_iter());
    }
}

/// Render a complete message the way the reader paints it, using only the
/// bundled fonts so committed screenshots do not depend on the host's fonts.
/// It shows the pictures the message holds itself, and loads nothing.
#[cfg(test)]
pub(crate) fn render_screenshot_email(
    html: &str,
    logical_width: u32,
    scale_factor: f32,
    appearance: EmailAppearance,
) -> Result<RenderedEmail, String> {
    let mut email = prepare_email_html_at_with_font_ctx(
        &ScannedHtml::new(html),
        Some(Arc::new(layout_block::EmbeddedPictures)),
        None,
        layout_size(
            logical_width as f32,
            INITIAL_HEIGHT as f32,
            scale_factor,
            1.0,
        ),
        create_email_font_ctx_with_system_fonts(false),
        appearance,
        &Repeated::default(),
    )?;
    // Its pictures came in as it was read.
    email.document.drain_pending_updates();
    render_prepared_cpu(&mut email, logical_width, INITIAL_HEIGHT, scale_factor)
}

#[cfg(test)]
fn prepare_email_html_with_provider(
    html: &str,
    net_provider: Option<Arc<dyn NetProvider>>,
) -> Result<PreparedEmail, String> {
    prepare_email_html_at(
        &ScannedHtml::new(html),
        net_provider,
        initial_layout_size(),
        EmailAppearance::default(),
    )
}
/// Read a message and lay it out at `size`, as `layout_size` gives it.
#[cfg(test)]
fn prepare_email_html_at(
    html: &ScannedHtml,
    net_provider: Option<Arc<dyn NetProvider>>,
    size: (u32, u32, u32, u32, u32),
    appearance: EmailAppearance,
) -> Result<PreparedEmail, String> {
    prepare_email_html_at_with_font_ctx(
        html,
        net_provider,
        None,
        size,
        build_email_font_ctx(),
        appearance,
        &Repeated::default(),
    )
}

#[cfg(test)]
fn prepare_email_html_with_font_ctx(
    html: &str,
    font_ctx: parley::FontContext,
) -> Result<PreparedEmail, String> {
    prepare_email_html_at_with_font_ctx(
        &ScannedHtml::new(html),
        None,
        None,
        initial_layout_size(),
        font_ctx,
        EmailAppearance::default(),
        &Repeated::default(),
    )
}

/// `ledger` is where `net_provider` writes what became of each image.
fn prepare_email_html_at_with_font_ctx(
    html: &ScannedHtml,
    net_provider: Option<Arc<dyn NetProvider>>,
    ledger: Option<&crate::remote::ResourceLedger>,
    size: (u32, u32, u32, u32, u32),
    font_ctx: parley::FontContext,
    appearance: EmailAppearance,
    repeated: &Repeated,
) -> Result<PreparedEmail, String> {
    let started = render_timings_enabled().then(Instant::now);
    let net_provider = net_provider
        .map(|provider| crate::remote::with_embedded_pictures(provider, ledger, html.pictures()));
    let (html, notice) = html.bounded();
    let html = html_parser_input(&html);
    struct PreparationAbort(Option<blitz_traits::net::AbortController>);
    impl Drop for PreparationAbort {
        fn drop(&mut self) {
            if let Some(abort) = self.0.take() {
                abort.abort();
            }
        }
    }
    let mut abort = PreparationAbort(Some(blitz_traits::net::AbortController::default()));
    let mut document = HtmlDocument::from_html(
        &html,
        DocumentConfig {
            image_decode_limits: Some(crate::remote::image_decode_limits()),
            decode_images_as_shown: true,
            viewport: Some(Viewport::new(
                size.0,
                size.1,
                f32::from_bits(size.2),
                appearance.scheme(),
            )),
            ua_stylesheets: email_user_agent_sheets(),
            net_provider,
            abort_signal: Some(abort.0.as_ref().unwrap().signal.clone()),
            font_ctx: Some(font_ctx),
            ..Default::default()
        },
    );

    #[cfg_attr(not(any(feature = "gpu-renderer", test)), allow(unused_variables))]
    let node_count = count_nodes(&document)
        .ok_or("Message structure exceeds rendering limits. Use plain text.")?;
    quotes::prepare(&mut document, repeated);
    details::prepare(&mut document);
    embedded::prepare(&mut document);
    if let Some(ledger) = ledger {
        // Blocked images were refused as the message was read. Failed before
        // the first layout, they don't take a second one, and that layout
        // covers every change so far.
        fail_unavailable_images(&mut document, ledger);
        document.drain_pending_updates();
    }
    let mut appearance = AppearanceDocument::new(appearance);
    appearance.resolve(&mut document);
    let links = collect_email_links(&document, f32::from_bits(size.3));

    if let Some(started) = started {
        eprintln!(
            "email prepare + initial layout: {:.2}ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }

    Ok(PreparedEmail {
        document,
        appearance,
        paint_cache: PaintCache::default(),
        #[cfg(any(feature = "gpu-renderer", test))]
        node_count,
        links,
        notice,
        abort: abort.0.take(),
        resolved_size: size,
        sections_changed: false,
    })
}

/// How many nodes a document has. None for more, or deeper, than is laid out.
fn count_nodes(document: &BaseDocument) -> Option<usize> {
    let mut stack = vec![(document.root_node().id, 0usize)];
    let mut count = 0usize;
    while let Some((id, depth)) = stack.pop() {
        count += 1;
        if depth > 96 || count > 30_000 {
            return None;
        }
        if let Some(node) = document.get_node(id) {
            stack.extend(node.children.iter().map(|id| (*id, depth + 1)));
        }
    }
    Some(count)
}

impl PreparedEmail {
    /// Its text, made anew.
    pub fn plain_text(&self) -> String {
        semantics::plain_text(&self.document)
    }

    /// Whether it has any, without making it.
    pub fn has_text(&self) -> bool {
        semantics::has_text(&self.document)
    }
}

/// Mail is `text/html`, which browsers parse as HTML whatever its doctype.
/// Blitz parses a document as XML when it starts with an XHTML doctype, an XML
/// declaration or an XHTML `<html>`, and there a `<br>` or `<img>` without a
/// closing slash swallows the content after it and a stylesheet's text
/// becomes markup. An HTML doctype on a line of
/// its own in front keeps it HTML (the check reads the first line), and the
/// HTML parser ignores the message's own doctype after it.
fn html_parser_input(html: &str) -> String {
    let html = html.strip_prefix('\u{feff}').unwrap_or(html);
    format!("<!DOCTYPE html>\n{html}")
}

/// Whether a web address puts a user name, or a password, before its site,
/// as https://bank.example@phish.example/ does, which reads as
/// bank.example and opens phish.example (RFC 3986 §7.6). No valid web
/// address holds one (the URL Standard's invalid-credentials), so such a
/// link neither shows as a link nor opens, as an image with one doesn't
/// load.
pub(crate) fn hides_its_site(url: &url::Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn browser_url(href: &str) -> Option<String> {
    let href = href.trim();
    if href.starts_with('#') {
        return Some(href.into());
    }
    let (scheme, _) = href.split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" | "mailto" | "tel" | "webcal" | "webcals" => url::Url::parse(href)
            .ok()
            .filter(|url| !hides_its_site(url))
            .map(|url| url.to_string()),
        _ => None,
    }
}

fn anchor_url_for_node(document: &HtmlDocument, node_id: NodeId) -> Option<String> {
    let anchor = anchor_for_node(document, node_id)?;
    document
        .get_node(anchor)?
        .data
        .attr(local_name!("href"))
        .and_then(browser_url)
}

/// The link a node is in: the nearest `<a>` around it.
fn anchor_for_node(document: &HtmlDocument, mut node_id: NodeId) -> Option<NodeId> {
    loop {
        let node = document.get_node(node_id)?;
        if node.data.is_element_with_tag_name(&local_name!("a")) {
            return Some(node_id);
        }
        node_id = node.parent?;
    }
}

fn collect_email_links(document: &HtmlDocument, logical_width: f32) -> Vec<EmailLink> {
    let mut boxes: BTreeMap<NodeId, (f32, f32, f32, f32)> = BTreeMap::new();
    let anchor = |mut id| -> Option<NodeId> {
        loop {
            let node = document.get_node(id)?;
            if !visible(node) {
                return None;
            }
            if node.data.is_element_with_tag_name(&local_name!("a"))
                && node
                    .data
                    .attr(local_name!("href"))
                    .and_then(browser_url)
                    .is_some()
            {
                return Some(id);
            }
            id = node.parent?;
        }
    };
    let mut add = |id: NodeId, source: NodeId, x: f32, y: f32, w: f32, h: f32| {
        if w <= 0.5 || h <= 0.5 {
            return;
        }
        let corners = [(x, y), (x + w, y), (x, y + h), (x + w, y + h)]
            .map(|(x, y)| painted_point(document, source, x, y));
        let mut rect = corners.iter().fold(
            (
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            ),
            |(x0, y0, x1, y1), &(x, y)| (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
        );
        for ancestor in document.node_chain(source) {
            let Some(node) = document.get_node(ancestor) else {
                continue;
            };
            if !node.clips_content() {
                continue;
            }
            let size = node.final_layout().size;
            let a = painted_point(document, ancestor, 0.0, 0.0);
            let b = painted_point(document, ancestor, size.width, size.height);
            rect = (
                rect.0.max(a.0.min(b.0)),
                rect.1.max(a.1.min(b.1)),
                rect.2.min(a.0.max(b.0)),
                rect.3.min(a.1.max(b.1)),
            );
        }
        if rect.2 <= rect.0
            || rect.3 <= rect.1
            || ![rect.0, rect.1, rect.2, rect.3]
                .iter()
                .all(|n| n.is_finite())
        {
            return;
        }
        boxes
            .entry(id)
            .and_modify(|r| {
                r.0 = r.0.min(rect.0);
                r.1 = r.1.min(rect.1);
                r.2 = r.2.max(rect.2);
                r.3 = r.3.max(rect.3);
            })
            .or_insert(rect);
    };
    // A link's text is laid out where its line is, which for text next to a
    // block is an anonymous block that only the layout tree holds.
    for id in layout_nodes(document) {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        if !visible(node)
            || document
                .node_chain(id)
                .iter()
                .any(|id| document.get_node(*id).is_some_and(|n| !visible(n)))
        {
            continue;
        }
        let Some(element) = node.element_data() else {
            continue;
        };
        if let Some(anchor_id) = anchor(id) {
            let size = node.final_layout().size;
            add(anchor_id, id, 0.0, 0.0, size.width, size.height);
        }
        if let Some(inline) = &element.inline_layout_data {
            let layout = node.final_layout();
            for line in inline.layout.lines() {
                for item in line.items() {
                    if let PositionedLayoutItem::GlyphRun(run) = item
                        && let Some(id) = anchor(run.style().brush.id)
                    {
                        add(
                            id,
                            node.id,
                            layout.padding.left
                                + layout.border.left
                                + run.offset() / inline.layout.scale(),
                            layout.padding.top
                                + layout.border.top
                                + inline.block_offset
                                + line.metrics().block_min_coord / inline.layout.scale(),
                            run.advance() / inline.layout.scale(),
                            (line.metrics().block_max_coord - line.metrics().block_min_coord)
                                / inline.layout.scale(),
                        );
                    }
                }
            }
        }
    }
    boxes
        .into_iter()
        .filter_map(|(id, (x0, y0, x1, y1))| {
            let node = document.get_node(id)?;
            let url = node.data.attr(local_name!("href")).and_then(browser_url)?;
            let text = subtree_text(document, id);
            let name = node
                .data
                .attr(local_name!("aria-label"))
                .map(str::to_owned)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| text.clone());
            Some(EmailLink {
                x: x0 / logical_width,
                y: y0 / logical_width,
                width: (x1 - x0) / logical_width,
                height: (y1 - y0) / logical_width,
                name: if name.is_empty() { url.clone() } else { name },
                url,
                text,
            })
        })
        .collect()
}
fn painted_point(document: &HtmlDocument, mut id: NodeId, mut x: f32, mut y: f32) -> (f32, f32) {
    while let Some(node) = document.get_node(id) {
        if let Some(t) = node.transform() {
            let [a, b, c, d, e, f] = t.as_coeffs();
            let scale = document.viewport().scale() as f64;
            let px = x as f64;
            let py = y as f64;
            x = (a * px + c * py + e / scale) as f32;
            y = (b * px + d * py + f / scale) as f32;
        }
        if node.try_stylo_element_data().is_some() {
            x += node.final_layout().location.x - node.scroll_offset().x as f32;
            y += node.final_layout().location.y - node.scroll_offset().y as f32;
        }
        let Some(parent) = node.layout_parent.get() else {
            break;
        };
        id = parent;
    }
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::{
        GpuEmailRenderer, InputModifiers, VelloCpuImageRenderer, paint_scene, prepare_email_html,
        render_prepared_cpu, render_to_buffer,
    };
    use crate::email_document::ScannedHtml;
    use crate::mail::fixtures;

    #[test]
    fn email_font_rules_override_the_fallback_fonts() {
        // The reader's fallback fonts are user-agent rules, so a message's own
        // fonts win, as they do over a browser's defaults.
        let family = |html: &str| {
            let mut prepared = prepare_email_html(html).unwrap();
            prepared.document.resolve(0.0);
            let node_id = prepared.document.query_selector("#x").unwrap().unwrap();
            let node = prepared.document.get_node(node_id).unwrap();
            format!(
                "{:?}",
                node.primary_styles().unwrap().get_font().font_family
            )
        };
        let fallback = family(r#"<p id="x">x</p>"#);
        assert!(fallback.contains("Arial"), "{fallback}");
        for html in [
            r#"<html><head><style>body{font-family:Georgia}</style></head><body><p id="x">x</p></body></html>"#,
            r#"<html><HEAD lang='en'><style>p{font-family:Georgia}</style></HEAD><body><p id="x">x</p></body></html>"#,
            r#"<body><header>h</header><p id="x" style="font-family: Georgia">x</p></body>"#,
        ] {
            let family = family(html);
            assert!(
                family.contains("Georgia") && !family.contains("Arial"),
                "{html}: {family}"
            );
        }
    }

    #[test]
    fn email_font_ctx_prefers_helvetica_neue_for_sans_serif_when_installed() {
        use parley::fontique::GenericFamily;

        let mut font_ctx = super::build_email_font_ctx();
        let Some(helvetica_neue) = font_ctx.collection.family_id("Helvetica Neue") else {
            // Host has no Helvetica Neue installed (e.g. a minimal CI image); nothing to assert.
            return;
        };
        let first = font_ctx
            .collection
            .generic_families(GenericFamily::SansSerif)
            .next();
        assert_eq!(first, Some(helvetica_neue));
    }

    #[test]
    fn symbols_are_text_unless_they_are_or_ask_to_be_emoji() {
        use parley::fontique::{
            Blob, Collection, CollectionOptions, FallbackKey, FontInfoOverride, GenericFamily,
            Script, SourceCache,
        };
        use std::sync::Arc;

        const CHINESE: &[u8] =
            include_bytes!("../resources/fonts/noto-sans-sc/NotoSansSC-Regular.otf");
        const EMOJI: &[u8] = crate::emoji_font::NOTO_EMOJI;

        let register = |fonts: &mut Collection, name: &str, font: &'static [u8]| {
            let blob = Blob::new(Arc::new(font) as _);
            let id = blob.id();
            let named = FontInfoOverride {
                family_name: Some(name),
                ..FontInfoOverride::default()
            };
            (fonts.register_fonts(blob, Some(named))[0].0, id)
        };
        // As on a Mac. The outline emoji font stands in for the system's fonts, as it has all
        // these symbols, and the bundled Chinese one for the font of Chinese, which has some too.
        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: false,
        });
        let (text, _) = register(&mut collection, "Text", crate::compose_editor::UI_FONT_DATA);
        let (chinese, in_chinese) = register(&mut collection, "Heiti SC", CHINESE);
        let (color, in_color) = register(&mut collection, "Apple Color Emoji", EMOJI);
        let (second, _) = register(&mut collection, "Apple Symbols", EMOJI);
        let (first, as_text) = register(&mut collection, "Zapf Dingbats", EMOJI);
        collection.set_generic_families(GenericFamily::Emoji, [color].into_iter());
        let han = FallbackKey::new(Script::from_bytes(*b"Hani"), None);
        collection.set_fallbacks(han, [chinese].into_iter());

        let symbols = crate::emoji_font::symbols_on("macos", &mut collection);
        super::fall_back_to(&mut collection, text, symbols);
        // In the order of the list, without those that aren't installed.
        let last = crate::emoji_font::last_symbols_on("macos", &mut collection);
        assert_eq!(last, [first, second, color]);
        crate::emoji_font::ask_last(&mut collection, last);

        let mut fonts = parley::FontContext {
            source_cache: SourceCache::new_shared(),
            collection,
        };
        let mut layouts = parley::LayoutContext::<[u8; 4]>::new();
        // After letters of these scripts a symbol takes their fallback.
        for before in ["", "a ", "愛", "ש ", "Да "] {
            for (symbol, font) in [
                ("❤", as_text),
                ("❤\u{fe0e}", as_text),
                ("❤\u{fe0f}", in_color),
                ("✔", as_text),
                ("✔\u{fe0f}", in_color),
                ("⌚", in_color),
                ("⌚\u{fe0e}", as_text),
                ("⌚\u{fe0f}", in_color),
                ("1\u{fe0f}\u{20e3}", in_color),
                // What the font for Chinese has keeps its look.
                ("☎", in_chinese),
                ("㊗", in_chinese),
                ("。", in_chinese),
            ] {
                let shown = format!("{before}{symbol}");
                let mut layout = layouts
                    .ranged_builder(&mut fonts, &shown, 1.0, true)
                    .build(&shown);
                layout.break_all_lines(None);
                let run = layout
                    .lines()
                    .flat_map(|line| line.runs())
                    .find(|run| run.text_range().contains(&before.len()))
                    .unwrap_or_else(|| panic!("no font for {shown:?}"));
                assert_eq!(run.font().data.id(), font, "the font of {shown:?}");
            }
        }
    }

    /// GitHub runs these tests on Linux. Run this one by hand, for example with a new macOS.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_has_every_font_for_symbols() {
        use parley::fontique::{Collection, CollectionOptions};

        let mut fonts = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: true,
        });
        for name in crate::emoji_font::SYMBOLS_ON_MACOS {
            assert!(fonts.family_id(name).is_some(), "no font named {name}");
        }
    }

    #[test]
    fn code_is_sized_like_browsers_size_monospace() {
        use parley::fontique::GenericFamily;

        // Browsers size plain `monospace` text at 13px where other text is
        // 16px, unless the family list names more than that one generic.
        let mut prepared = prepare_email_html(
            r#"<pre id="pre">x</pre><p><code id="code">y</code></p><p><code id="named" style="font-family: monospace, monospace">z</code></p>"#,
        )
        .unwrap();
        prepared.document.resolve(0.0);
        let font_size = |id: &str| {
            let node_id = prepared
                .document
                .query_selector(&format!("#{id}"))
                .unwrap()
                .unwrap();
            let node = prepared.document.get_node(node_id).unwrap();
            node.primary_styles()
                .unwrap()
                .get_font()
                .font_size
                .computed_size()
                .px()
        };
        assert_eq!(font_size("pre"), 13.0);
        assert_eq!(font_size("code"), 13.0);
        assert_eq!(font_size("named"), 16.0);

        let mut font_ctx = super::build_email_font_ctx();
        if let Some(dejavu) = font_ctx.collection.family_id("DejaVu Sans Mono") {
            let first = font_ctx
                .collection
                .generic_families(GenericFamily::Monospace)
                .next();
            assert_eq!(first, Some(dejavu));
        }
    }

    #[test]
    fn fixture_messages_prepare_as_retained_blitz_documents() {
        for email in fixtures() {
            let prepared = prepare_email_html(&email.html).expect("fixture should parse");
            assert!(!prepared.plain_text().is_empty());
        }

        let linked = prepare_email_html(&fixtures()[1].html).expect("linked fixture should parse");
        assert_eq!(linked.links.len(), 2);
    }

    #[test]
    fn html_links_expose_clickable_blitz_bounds() {
        let rendered = prepare_email_html(
            r#"<!doctype html><html><body><p><a href="https://example.com">Open example</a></p></body></html>"#,
        )
        .expect("link should parse");

        assert_eq!(rendered.links.len(), 1);
        assert_eq!(rendered.links[0].url, "https://example.com/");
        assert!(rendered.links[0].width > 0.0);
        assert!(rendered.links[0].height > 0.0);
        assert!(rendered.links[0].x >= 0.0 && rendered.links[0].x < 1.0);
    }

    #[test]
    fn links_that_hide_their_site_behind_a_user_name_are_not_links() {
        let rendered = prepare_email_html(
            r#"<!doctype html><html><body><p>
            <a href="https://bank.example@phish.example/">https://bank.example</a>
            <a href="https://user:secret@phish.example/login">Sign in</a>
            <a href="https://bank.example/">Your bank</a>
            </p></body></html>"#,
        )
        .expect("links should parse");

        assert_eq!(rendered.links.len(), 1);
        assert_eq!(rendered.links[0].url, "https://bank.example/");
    }

    #[test]
    fn copied_text_excludes_styles_and_scripts() {
        let rendered = prepare_email_html(
            r#"<html><head><style>.hidden { color: red }</style></head><body><p>Hello <b>world</b></p><script>alert('no')</script></body></html>"#,
        )
        .expect("email should parse");

        assert_eq!(rendered.plain_text(), "Hello world");
    }

    #[test]
    fn a_message_has_text_when_there_is_some_to_copy() {
        for body in [
            "<div><p> </p><p>Hello</p></div>",
            "<ul><li></li></ul>",
            "<img alt='Logo'>",
            "<details><summary></summary>Hidden</details>",
            "",
            "<p> &nbsp; <br></p>",
            "<img alt=' '><img>",
            "<p style='display:none'>Hidden</p>",
            "<p style='visibility:hidden'>Hidden</p>",
            "<style>p { color: red }</style>",
        ] {
            let prepared = prepare_email_html(&format!("<body>{body}</body>")).unwrap();
            let text = prepared.plain_text();
            assert_eq!(prepared.has_text(), !text.is_empty(), "{body}: {text:?}");
        }
    }

    #[test]
    fn display_none_content_does_not_generate_email_layout_or_pixels() {
        let html = flectar_mail_core::mime::sanitize_html(
            r#"<html><head><title>Metadata title</title><style>.content { height:40px;background:#ef3340 }</style></head><body style="margin:0">
                <span id="preheader" style="display:none;font-size:1px;line-height:1px;max-height:0;max-width:0;opacity:0;overflow:hidden">Hidden preview text</span>
                <div id="content" class="content">Visible content</div>
            </body></html>"#,
        );
        let mut prepared = prepare_email_html(&html).expect("email should parse");
        prepared.document.resolve(0.0);

        let preheader_id = prepared
            .document
            .query_selector("span")
            .expect("selector should parse")
            .expect("preheader should exist in the DOM");
        let preheader = prepared
            .document
            .get_node(preheader_id)
            .expect("preheader node should exist");
        assert_eq!(preheader.final_layout().size.height, 0.0);

        let content_id = prepared
            .document
            .query_selector("div")
            .expect("selector should parse")
            .expect("visible content should exist");
        let content = prepared
            .document
            .get_node(content_id)
            .expect("content node should exist");
        assert_eq!(content.absolute_position(0.0, 0.0).y, 0.0);
        assert!(!prepared.plain_text().contains("Metadata title"));
        assert!(prepared.plain_text().contains("Visible content"));
    }

    #[test]
    fn visibility_hidden_content_does_not_extend_the_message_surface() {
        let mut prepared = prepare_email_html(
            r#"<body style="margin:0"><div style="height:40px">Visible</div><div style="visibility:hidden;height:5000px">Hidden</div></body>"#,
        )
        .unwrap();
        let frame = render_prepared_cpu(&mut prepared, 520, 900, 1.0).unwrap();
        assert!(
            frame.height < 200,
            "hidden preheaders must not push message actions down: {}px",
            frame.height
        );
    }

    #[test]
    fn a_cleared_message_takes_its_notice_along() {
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(
            prepare_email_html("<div style='width:5000px;height:10px'>Wide</div>").unwrap(),
        );
        assert!(renderer.notice.is_some());
        renderer.clear();
        assert_eq!(renderer.notice, None);
    }

    #[cfg(feature = "gpu-renderer")]
    #[test]
    fn replacing_a_document_does_not_teardown_the_shared_gpu_pipeline() {
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepare_email_html("<p>First message</p>").unwrap());
        renderer.clear();
        assert_eq!(renderer.backend.borrow().gpu_teardown_count, 0);

        renderer.teardown_gpu();
        assert_eq!(renderer.backend.borrow().gpu_teardown_count, 1);
    }

    #[test]
    fn highly_fragmented_documents_prefer_the_bounded_software_renderer() {
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepare_email_html("<p>Ordinary message</p>").unwrap());
        assert!(!renderer.prefers_software_rendering());

        let html = format!(
            "<body>{}</body>",
            "<span></span>".repeat(super::MAX_GPU_EMAIL_NODES)
        );
        renderer.set_email(prepare_email_html(&html).unwrap());
        assert!(renderer.prefers_software_rendering());
        let frame = renderer
            .render_cpu_if_needed(560, 700, 1.0)
            .unwrap()
            .expect("compatibility mode should produce a frame");
        assert!(frame.tiles.len() <= 3, "the tile cache must remain bounded");
    }

    /// Asked again for every frame, the GPU would fail every time, and drop the
    /// tiles painted without it.
    #[test]
    fn a_message_the_gpu_cannot_paint_stays_with_the_software_renderer() {
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepare_email_html("<p>Ordinary message</p>").unwrap());
        renderer.refuse_gpu();
        // The software renderer may fit it to the reader at another zoom.
        renderer.zoom = 0.8;
        assert!(renderer.prefers_software_rendering());
        renderer.set_zoom(1.5);
        assert!(!renderer.prefers_software_rendering());
        renderer.refuse_gpu();
        renderer.set_auto_fit(true);
        assert!(!renderer.prefers_software_rendering());
        renderer.refuse_gpu();
        renderer.set_email(prepare_email_html("<p>The next message</p>").unwrap());
        assert!(!renderer.prefers_software_rendering());
    }

    #[test]
    fn remote_image_detection_ignores_links_and_finds_image_sources() {
        let remote = |html| ScannedHtml::new(html).has_remote_images();
        assert!(!remote(r#"<p><a href="https://example.com">Open</a></p>"#));
        assert!(remote(
            r#"<img alt="logo" src="https://cdn.example.com/logo.png">"#
        ));
        assert!(remote(
            r#"<div style="background-image: url( 'https://cdn.example.com/hero.jpg' )"></div>"#
        ));
    }

    #[test]
    fn a_message_is_painted_over_an_opaque_white_canvas() {
        let mut email = prepare_email_html(
            "<body style='margin:0'><div style='width:50px;height:50px;background:rgba(200,100,50,0.5)'></div></body>",
        )
        .unwrap();
        let picture = render_prepared_cpu(&mut email, 100, 100, 1.0)
            .unwrap()
            .picture();
        let at = |x: usize, y: usize| picture.as_slice()[y * 100 + x];

        assert_eq!(at(75, 25), slint::Rgba8Pixel::new(255, 255, 255, 255));
        let blended = at(25, 25);
        for (actual, expected) in [(blended.r, 228), (blended.g, 178), (blended.b, 153)] {
            assert!(actual.abs_diff(expected) <= 1, "painted {blended:?}");
        }
        assert_eq!(blended.a, 255);
    }

    #[test]
    fn software_surface_crops_blank_space_and_tiles_long_mail() {
        let mut short = prepare_email_html(
            r#"<html><body style="margin:0"><p style="margin:0;font-size:16px">Short message</p></body></html>"#,
        )
        .expect("short email should parse");
        let short_frame =
            render_prepared_cpu(&mut short, 520, 900, 1.0).expect("short email should render");
        assert_eq!(short_frame.width, 520);
        assert!(
            (64..300).contains(&short_frame.height),
            "short mail should not retain the full canvas: {}px",
            short_frame.height
        );

        let mut long = prepare_email_html(
            r#"<html><body style="margin:0"><div style="height:1800px">Long message</div></body></html>"#,
        )
        .expect("long email should parse");
        let long_frame =
            render_prepared_cpu(&mut long, 520, 900, 1.0).expect("long email should render");
        assert_eq!(long_frame.height, 1812);
        assert_eq!(long_frame.tiles.len(), 8);
    }

    #[test]
    fn tray_releases_pixels_and_restores_scrolled_document() {
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(
            prepare_email_html("<body><div style='height:5000px'>Retained document</div></body>")
                .unwrap(),
        );
        renderer.set_visible_region(1500.0, 400.0);
        let frame = renderer
            .render_cpu_if_needed(520, 400, 1.0)
            .unwrap()
            .unwrap();
        let positions: Vec<_> = frame.tiles.iter().map(|t| (t.y, t.height)).collect();
        drop(frame);
        assert!(renderer.backend.borrow().cpu_painter.is_some());
        renderer.set_suspended(true);
        assert!(renderer.tiles.is_empty());
        assert!(renderer.backend.borrow().cpu_painter.is_none());
        assert!(renderer.has_document());
        assert!(!renderer.needs_repaint());
        assert!(
            renderer
                .render_cpu_if_needed(520, 400, 1.0)
                .unwrap()
                .is_none()
        );
        assert_eq!(renderer.visible_scroll_y, 1500.0);
        renderer.set_suspended(false);
        let restored = renderer
            .render_cpu_if_needed(520, 400, 1.0)
            .unwrap()
            .unwrap();
        assert_eq!(
            positions,
            restored
                .tiles
                .iter()
                .map(|t| (t.y, t.height))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn software_renderer_keeps_only_viewport_adjacent_tiles() {
        let prepared = prepare_email_html(
            r#"<html><body style="margin:0"><div style="height:5000px">Long message</div></body></html>"#,
        )
        .expect("long email should parse");
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepared);
        renderer.set_visible_region(0.0, 400.0);
        renderer
            .render_cpu_if_needed(520, 400, 1.0)
            .expect("initial tiles should render")
            .expect("initial frame should exist");
        assert!(renderer.tiles.len() <= 3);

        renderer.set_visible_region(1_500.0, 400.0);
        renderer
            .render_cpu_if_needed(520, 400, 1.0)
            .expect("scrolled tiles should render")
            .expect("scrolled frame should exist");
        assert!(renderer.tiles.len() <= 5);
        assert!(!renderer.tiles.contains_key(&0));
    }

    #[test]
    fn passive_pointer_motion_does_not_dirty_email_tiles() {
        let prepared = prepare_email_html(r#"<html><body><p>Pointer test</p></body></html>"#)
            .expect("email should parse");
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepared);
        renderer
            .render_cpu_if_needed(520, 400, 1.0)
            .expect("initial tile should render");

        assert!(!renderer.handle_pointer_event(20.0, 20.0, "move", InputModifiers::default()));
        assert!(!renderer.dirty);
    }

    #[test]
    fn inline_email_cta_background_is_painted() {
        let mut prepared = prepare_email_html(
            r#"<html><body style="margin:0"><p style="margin:0"><a href="https://example.com" style="background-color:#4b5fff;color:white;font-size:20px">Open mail</a></p></body></html>"#,
        )
        .expect("CTA should parse");
        prepared.document.resolve(0.0);
        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| paint_scene(scene, &mut prepared.document, 1.0, 240, 60, 0, 0),
            240,
            60,
        );

        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[2] > 180 && pixel[0] < 140 && pixel[3] > 200),
            "CTA background color should be visible behind its white label"
        );
    }

    #[test]
    fn instagram_table_cta_background_and_label_are_painted() {
        let mut prepared = prepare_email_html(
            r##"<html><body style="margin:0;padding:0" bgcolor="#ffffff">
            <table border="0" width="100%" cellspacing="0" cellpadding="0"><tr>
              <td style="min-width:394px"><a href="https://instagram.com" style="color:#1b74e4;text-decoration:none">
                <table border="0" width="100%" cellspacing="0" cellpadding="0" style="border-collapse:initial"><tr>
                  <td style="border-radius:12px;text-align:center;display:block;padding:10px 16px 14px 16px;margin:0 2px 0 auto;min-width:370px;background-color:#4A5DF9">
                    <a href="https://instagram.com" style="text-decoration:none;display:block"><center><font size="3"><span style="white-space:nowrap;font-weight:600;color:#fff;font-size:16px;line-height:16px">Abrir Instagram</span></font></center></a>
                  </td>
                </tr></table>
              </a></td>
            </tr></table></body></html>"##,
        )
        .expect("Instagram CTA should parse");
        prepared.document.resolve(0.0);
        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| paint_scene(scene, &mut prepared.document, 1.0, 520, 100, 0, 0),
            520,
            100,
        );

        let blue_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[2] > 180 && pixel[0] < 140 && pixel[3] > 200)
            .count();
        assert!(blue_pixels > 5_000, "full table CTA should paint blue");
        assert!(
            prepared.plain_text().contains("Abrir Instagram"),
            "CTA label should remain in the document"
        );
    }

    #[test]
    fn collapsed_email_table_keeps_a_cell_top_border() {
        let mut prepared = prepare_email_html(
            r#"<html><body style="margin:0;background:#f6f6f6">
              <table width="240" border="0" cellspacing="0" cellpadding="0"
                     style="border-collapse:collapse">
                <tr><td style="height:50px;border-top:10px solid #f38020;background:#fff">&nbsp;</td></tr>
              </table>
            </body></html>"#,
        )
        .expect("collapsed table should parse");
        prepared.document.resolve(0.0);
        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| paint_scene(scene, &mut prepared.document, 1.0, 260, 80, 0, 0),
            260,
            80,
        );

        let orange_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[0] > 220 && (80..170).contains(&pixel[1]) && pixel[2] < 80)
            .count();
        assert!(
            orange_pixels > 1_500,
            "a collapsed cell border spanning 240px should remain visible, got {orange_pixels} orange pixels"
        );
    }

    #[test]
    fn borderless_collapsed_table_has_no_latent_border_gaps() {
        let mut prepared = prepare_email_html(
            r#"<html><body style="margin:0">
              <table id="layout-table" width="200" border="0" cellspacing="0" cellpadding="0"
                     style="border-collapse:collapse">
                <tr><td id="first-row" style="height:20px"></td><td style="height:20px"></td></tr>
                <tr><td id="second-row" style="height:20px"></td><td style="height:20px"></td></tr>
              </table>
            </body></html>"#,
        )
        .expect("borderless table should parse");
        prepared.document.resolve(0.0);

        let table = prepared
            .document
            .get_node(
                prepared
                    .document
                    .get_element_by_id("layout-table")
                    .expect("table should exist"),
            )
            .expect("table node should exist");
        let first = prepared
            .document
            .get_node(
                prepared
                    .document
                    .get_element_by_id("first-row")
                    .expect("first cell should exist"),
            )
            .expect("first cell node should exist");
        let second = prepared
            .document
            .get_node(
                prepared
                    .document
                    .get_element_by_id("second-row")
                    .expect("second cell should exist"),
            )
            .expect("second cell node should exist");

        assert_eq!(
            table.final_layout().size.height,
            first.final_layout().size.height + second.final_layout().size.height,
            "the table must contain only its rows, without synthetic border gaps"
        );
        assert_eq!(
            second.absolute_position(0.0, 0.0).y - first.absolute_position(0.0, 0.0).y,
            first.final_layout().size.height,
            "CSS border widths with border-style:none must not become row spacing"
        );
    }

    #[test]
    fn css_table_with_direct_cells_gets_an_anonymous_row() {
        let html = flectar_mail_core::mime::sanitize_html(
            r#"<html><head><style>
              .inner-grid { display:table; width:320px; table-layout:fixed; }
              .column { float:left; display:table-cell; width:160px; vertical-align:top; }
            </style></head><body style="margin:0;background:#fff">
              <div class="inner-grid">
                <div id="css-table-cell-one" class="column" style="background:#fff">
                  <strong style="font-size:18px;color:#000">Visible content</strong>
                </div>
                <div id="css-table-cell-two" class="column" style="background:#fff">
                  <strong style="font-size:18px;color:#000">More content</strong>
                </div>
              </div>
            </body></html>"#,
        );
        let mut prepared = prepare_email_html(&html).expect("CSS table should parse");
        prepared.document.resolve(0.0);

        let cell = prepared
            .document
            .get_node(
                prepared
                    .document
                    .get_element_by_id("css-table-cell-one")
                    .expect("CSS table cell should exist"),
            )
            .expect("CSS table cell node should exist");
        let second_cell = prepared
            .document
            .get_node(
                prepared
                    .document
                    .get_element_by_id("css-table-cell-two")
                    .expect("second CSS table cell should exist"),
            )
            .expect("second CSS table cell node should exist");
        assert!(
            cell.final_layout().size.height > 10.0 && second_cell.final_layout().size.height > 10.0,
            "a direct table-cell child needs a browser-generated anonymous row"
        );
        let first_origin = cell.absolute_position(0.0, 0.0);
        let second_origin = second_cell.absolute_position(0.0, 0.0);
        assert!(
            second_origin.x > first_origin.x && second_origin.y == first_origin.y,
            "consecutive anonymous cells should share the generated row"
        );

        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| paint_scene(scene, &mut prepared.document, 1.0, 360, 60, 0, 0),
            360,
            60,
        );
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| { pixel[0] < 80 && pixel[1] < 80 && pixel[2] < 80 && pixel[3] > 200 }),
            "content inside a CSS-generated table must be painted"
        );
    }

    #[test]
    fn inline_table_button_paints_its_text() {
        let html = flectar_mail_core::mime::sanitize_html(
            r##"<html><head><style>
              a { color:#ff6633 !important; }
              .button a { color:#000 !important; }
            </style></head><body style="margin:0;background:#fff">
              <table width="100%" border="0" cellspacing="0" cellpadding="0" style="border-collapse:collapse">
                <tr style="white-space:nowrap;background:#fff"><td style="white-space:normal;background:#fff;padding:0 40px">
                  <table class="button" border="0" cellspacing="0" cellpadding="0" bgcolor="#ff6633"
                         style="border-collapse:collapse;border-radius:8px;display:inline-block">
                    <tr><td style="font-family:Arial,sans-serif;font-size:18px;padding:7px 27px;text-align:center">
                      <div><a href="https://example.com" style="color:#000;text-decoration:none">Log in</a></div>
                    </td></tr>
                  </table>
                </td></tr>
              </table>
            </body></html>"##,
        );
        let mut prepared = prepare_email_html(&html).expect("inline table button should parse");
        prepared.document.resolve(0.0);
        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| paint_scene(scene, &mut prepared.document, 1.0, 180, 70, 0, 0),
            180,
            70,
        );

        let dark_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[0] < 70 && pixel[1] < 70 && pixel[2] < 70 && pixel[3] > 200)
            .count();
        assert!(
            dark_pixels > 20,
            "the inline table CTA label should be painted, got {dark_pixels} dark pixels"
        );
    }

    #[test]
    fn retained_document_selection_is_copiable() {
        let prepared =
            prepare_email_html(r#"<html><body><p>Hello selectable world</p></body></html>"#)
                .expect("email should parse");
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepared);

        assert!(renderer.select_all());
        assert!(renderer.has_selection());
        assert_eq!(
            renderer.selected_text().as_deref(),
            Some("Hello selectable world")
        );
        assert_eq!(
            renderer.handle_key_event(
                "c",
                true,
                false,
                InputModifiers::new(true, false, false, false)
            ),
            Some("Hello selectable world".to_owned())
        );
    }

    #[test]
    fn pointer_drag_selects_rendered_email_text() {
        let prepared = prepare_email_html(
            r#"<html><body style="margin:0"><p style="margin:0;font-size:20px">Drag across this selectable line</p></body></html>"#,
        )
        .expect("email should parse");
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepared);

        renderer.handle_pointer_event(2.0, 10.0, "down", InputModifiers::default());
        renderer.handle_pointer_event(210.0, 10.0, "move", InputModifiers::default());
        renderer.handle_pointer_event(210.0, 10.0, "up", InputModifiers::default());

        assert!(renderer.has_selection());
        assert!(
            renderer
                .selected_text()
                .is_some_and(|text| !text.is_empty())
        );
    }

    #[test]
    fn select_all_and_find_reach_text_beside_a_block() {
        let prepared = prepare_email_html(
            r#"<html><body><div>Loose words<p>Paragraph</p>Tail</div></body></html>"#,
        )
        .expect("email should parse");
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepared);

        assert!(renderer.select_all());
        let text = renderer.selected_text().expect("all text selected");
        assert!(
            text.contains("Loose words") && text.contains("Paragraph") && text.contains("Tail"),
            "{text:?}"
        );
        assert_eq!(renderer.find("loose", 0).1, 1);
        assert_eq!(renderer.selected_text().as_deref(), Some("Loose"));
    }

    #[test]
    fn double_click_selects_a_word() {
        let prepared = prepare_email_html(
            r#"<html><body style="margin:0"><p style="margin:0;font-size:20px">Double click selects this word</p></body></html>"#,
        )
        .expect("email should parse");
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepared);

        for _ in 0..2 {
            renderer.handle_pointer_event(85.0, 10.0, "down", InputModifiers::default());
            renderer.handle_pointer_event(85.0, 10.0, "up", InputModifiers::default());
        }

        let selected = renderer.selected_text().expect("word should be selected");
        assert!(!selected.is_empty());
        assert!(!selected.chars().any(char::is_whitespace));
    }

    #[test]
    fn blitz_resource_provider_loads_embedded_images() {
        use std::time::Duration;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime should build");
        let mut renderer = GpuEmailRenderer::default();
        renderer
            .configure_resources(runtime.handle().clone(), false)
            .expect("resource provider should build");
        let prepared = renderer
            .prepare_email_html(
                r#"<html><body><img alt="pixel" src="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="></body></html>"#,
                false,
            )
            .expect("email should parse");
        renderer.set_email(prepared);

        let mut loaded = false;
        for _ in 0..20 {
            runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
            renderer.poll_resources();
            let email = renderer.email.as_ref().expect("email retained");
            let image_id = email
                .document
                .query_selector("img")
                .expect("selector valid")
                .expect("image exists");
            loaded = email
                .document
                .get_node(image_id)
                .and_then(|node| node.element_data())
                .and_then(|element| element.raster_image_data())
                .is_some();
            if loaded {
                break;
            }
        }

        assert!(loaded, "data URI should decode into a raster image");
    }

    #[test]
    #[cfg(feature = "remote-content")]
    fn blitz_resource_provider_rejects_loopback_images() {
        use std::{
            io::{Cursor, Read, Write},
            net::TcpListener,
            thread,
            time::{Duration, Instant},
        };

        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("test PNG should encode");
        let png = png.into_inner();

        let listener = TcpListener::bind("127.0.0.1:0").expect("test server should bind");
        listener
            .set_nonblocking(true)
            .expect("test listener should be nonblocking");
        let address = listener
            .local_addr()
            .expect("test server should have an address");
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_millis(200);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(1)))
                            .expect("test stream timeout should apply");
                        let mut request = [0_u8; 1024];
                        let _ = stream.read(&mut request);
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            png.len()
                        )
                        .expect("test response header should write");
                        stream
                            .write_all(&png)
                            .expect("test response body should write");
                        return true;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("test server failed: {error}"),
                }
            }
            false
        });

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime should build");
        let mut renderer = GpuEmailRenderer::default();
        renderer
            .configure_resources(runtime.handle().clone(), true)
            .expect("resource provider should build");
        let prepared = renderer
            .prepare_email_html(
                &format!(
                    r#"<html><body><img alt="remote pixel" src="http://{address}/pixel.png"></body></html>"#
                ),
                false,
            )
            .expect("email should parse");
        renderer.set_email(prepared);

        let mut loaded = false;
        for _ in 0..20 {
            runtime.block_on(async { tokio::time::sleep(Duration::from_millis(10)).await });
            renderer.poll_resources();
            let email = renderer.email.as_ref().expect("email retained");
            let image_id = email
                .document
                .query_selector("img")
                .expect("selector valid")
                .expect("image exists");
            loaded = email
                .document
                .get_node(image_id)
                .and_then(|node| node.element_data())
                .and_then(|element| element.raster_image_data())
                .is_some();
            if loaded {
                break;
            }
        }

        assert!(!server.join().expect("test server should finish"));
        assert!(
            !loaded,
            "Loopback images must remain blocked in production and tests"
        );
    }

    #[test]
    fn borderless_collapsed_email_table_does_not_paint_a_black_grid() {
        let mut prepared = prepare_email_html(
            r#"<html><body style="margin:0"><table style="border-collapse:collapse;width:200px;height:100px"><tr><td></td><td></td></tr><tr><td></td><td></td></tr></table></body></html>"#,
        )
        .expect("email should parse");
        prepared.document.resolve(0.0);
        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| {
                paint_scene(scene, &mut prepared.document, 1.0, 220, 120, 0, 0);
            },
            220,
            120,
        );

        let dark_opaque_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] > 0 && pixel[0] < 32 && pixel[1] < 32 && pixel[2] < 32)
            .count();
        assert_eq!(dark_opaque_pixels, 0);
    }
}
