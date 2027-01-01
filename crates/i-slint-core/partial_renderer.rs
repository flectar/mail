// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Module for a renderer proxy that tries to render only the parts of the tree that have changed.
//!
//! This is the way the partial renderer work:
//!
//! 1. [`PartialRenderer::compute_dirty_regions`] will go over the items and try to compute the region that needs to be repainted.
//!    If either the bounding box has changed, or the PropertyTracker that tracks the rendering properties is dirty, then the
//!    region is marked dirty.
//!    That pass also register dependencies on every geometry, and on the non-dirty property trackers.
//!    It passes over what is below an item when nothing in there changed, see [`ChildrenGroup`].
//! 2. The Renderer calls [`PartialRenderer::filter_item`] For most items.
//!    This assume that the cached geometry was requested in the previous step. So it will not register new dependencies.
//! 3. Then the renderer calls the rendering function for each item that needs to be rendered.
//!    This register dependencies only on the rendering tracker.
//!

use crate::Coord;
use crate::item_rendering::{
    ItemRenderer, ItemRendererFeatures, RenderBorderRectangle, RenderImage, RenderRectangle,
    RenderText,
};
use crate::item_tree::{
    ItemTreeRc, ItemTreeWeak, ItemVisitor, ItemVisitorVTable, TraversalOrder, VisitChildrenResult,
};
#[cfg(feature = "path")]
use crate::items::Path;
use crate::items::{
    BackdropBlur, BoxShadow, Clip, ItemRc, ItemRef, Layer, Opacity, RenderingResult, TextInput,
};
use crate::lengths::{
    ItemTransform, LogicalBorderRadius, LogicalPoint, LogicalPx, LogicalRect, LogicalSize,
    LogicalVector, ScaleFactor,
};
use crate::properties::PropertyTracker;
use crate::window::WindowAdapter;
use alloc::boxed::Box;
use alloc::rc::Rc;
use core::cell::{Cell, RefCell};
use core::pin::Pin;

/// This structure must be present in items that are Rendered and contains information.
/// Used by the backend.
#[derive(Default, Debug)]
#[repr(C)]
pub struct CachedRenderingData {
    /// Used and modified by the backend, should be initialized to 0 by the user code
    pub(crate) cache_index: Cell<usize>,
    /// Used and modified by the backend, should be initialized to 0 by the user code.
    /// The backend compares this generation against the one of the cache to verify
    /// the validity of the cache_index field.
    pub(crate) cache_generation: Cell<usize>,
}

impl CachedRenderingData {
    /// This function can be used to remove an entry from the rendering cache for a given item, if it
    /// exists, i.e. if any data was ever cached. This is typically called by the graphics backend's
    /// implementation of the release_item_graphics_cache function.
    fn release(
        &self,
        cache: &mut PartialRendererCache,
    ) -> Option<CachedItemBoundingBoxAndTransform> {
        if self.cache_generation.get() == cache.generation() {
            let index = self.cache_index.get();
            self.cache_generation.set(0);
            Some(cache.remove(index).data)
        } else {
            None
        }
    }

    /// Return the value if it is in the cache
    fn get_entry<'a>(
        &self,
        cache: &'a mut PartialRendererCache,
    ) -> Option<&'a mut PartialRenderingCachedData> {
        let index = self.cache_index.get();
        if self.cache_generation.get() == cache.generation() { cache.get_mut(index) } else { None }
    }
}

/// After rendering an item, we cache the geometry and the transform it applies to
/// children.
///
/// `sibling_index` (the item's rank among all its z-ordered siblings when it was last
/// visited; compared in `compute_dirty_regions` against the rank counted over the items
/// that already had a cache entry, so appearing siblings don't shift it) is a `u16` stored
/// in each variant, so it fits the enum's padding without growing the cache entry on 32- or
/// 64-bit. It is excluded from geometry comparisons.
#[derive(Clone)]
pub enum CachedItemBoundingBoxAndTransform {
    /// A regular item with a translation
    RegularItem {
        /// The item's bounding rect relative to its parent.
        bounding_rect: LogicalRect,
        /// The item's offset relative to its parent.
        offset: LogicalVector,
        sibling_index: u16,
    },
    /// An item such as Rotate that defines an additional transformation
    ItemWithTransform {
        /// The item's bounding rect relative to its parent.
        bounding_rect: LogicalRect,
        /// The item's transform to apply to children.
        transform: Box<ItemTransform>,
        sibling_index: u16,
    },
    /// A clip item.
    ClipItem {
        /// The item's geometry relative to its parent.
        geometry: LogicalRect,
        sibling_index: u16,
    },
}

impl CachedItemBoundingBoxAndTransform {
    fn bounding_rect(&self) -> &LogicalRect {
        match self {
            CachedItemBoundingBoxAndTransform::RegularItem { bounding_rect, .. } => bounding_rect,
            CachedItemBoundingBoxAndTransform::ItemWithTransform { bounding_rect, .. } => {
                bounding_rect
            }
            CachedItemBoundingBoxAndTransform::ClipItem { geometry, .. } => geometry,
        }
    }

    fn transform(&self) -> ItemTransform {
        match self {
            CachedItemBoundingBoxAndTransform::RegularItem { offset, .. } => {
                ItemTransform::translation(offset.x as f32, offset.y as f32)
            }
            CachedItemBoundingBoxAndTransform::ItemWithTransform { transform, .. } => **transform,
            CachedItemBoundingBoxAndTransform::ClipItem { geometry, .. } => {
                ItemTransform::translation(geometry.origin.x as f32, geometry.origin.y as f32)
            }
        }
    }

    fn sibling_index(&mut self) -> &mut u16 {
        match self {
            CachedItemBoundingBoxAndTransform::RegularItem { sibling_index, .. }
            | CachedItemBoundingBoxAndTransform::ItemWithTransform { sibling_index, .. }
            | CachedItemBoundingBoxAndTransform::ClipItem { sibling_index, .. } => sibling_index,
        }
    }

    /// Compare the geometry (bounding rect, transform, clip), ignoring `sibling_index`.
    fn same_geometry(&self, other: &Self) -> bool {
        use CachedItemBoundingBoxAndTransform::*;
        match (self, other) {
            (
                RegularItem { bounding_rect: a, offset: oa, .. },
                RegularItem { bounding_rect: b, offset: ob, .. },
            ) => a == b && oa == ob,
            (
                ItemWithTransform { bounding_rect: a, transform: ta, .. },
                ItemWithTransform { bounding_rect: b, transform: tb, .. },
            ) => a == b && ta == tb,
            (ClipItem { geometry: a, .. }, ClipItem { geometry: b, .. }) => a == b,
            _ => false,
        }
    }

    fn new<T: ItemRendererFeatures>(
        item_rc: &ItemRc,
        window_adapter: &Rc<dyn WindowAdapter>,
        geometry: LogicalRect,
        sibling_index: u16,
    ) -> Self {
        if item_rc.borrow().as_ref().clips_children() {
            return Self::ClipItem { geometry, sibling_index };
        }

        let bounding_rect =
            crate::item_rendering::rendered_bounding_rect(item_rc, &geometry, window_adapter);

        if let Some(complex_child_transform) = (T::SUPPORTS_TRANSFORMATIONS
            && window_adapter.renderer().supports_transformations())
        .then(|| item_rc.children_transform())
        .flatten()
        {
            Self::ItemWithTransform {
                bounding_rect,
                transform: complex_child_transform
                    .then_translate(geometry.origin.to_vector().cast())
                    .into(),
                sibling_index,
            }
        } else {
            Self::RegularItem { bounding_rect, offset: geometry.origin.to_vector(), sibling_index }
        }
    }
}

struct PartialRenderingCachedData {
    /// The geometry of the item as it was previously rendered.
    pub data: CachedItemBoundingBoxAndTransform,
    /// The property tracker that should be used to evaluate whether the item needs to be re-rendered
    pub tracker: Option<core::pin::Pin<Box<PropertyTracker>>>,
    /// The last visit registered `tracker` with what is around the item, so a change of what it
    /// reads is noticed there. That stays so when the item is drawn again.
    registered: bool,
    /// Everything below the item, unless that is little.
    children: Option<Pin<Rc<ChildrenGroup>>>,
}
impl PartialRenderingCachedData {
    fn new(data: CachedItemBoundingBoxAndTransform) -> Self {
        Self { data, tracker: None, registered: false, children: None }
    }
}

/// Everything below an item, trees nested in it included. While nothing in it changes,
/// [`PartialRenderer::compute_dirty_regions`] passes over it.
///
/// It is in an `Rc` because the cache isn't borrowed while the children are visited.
#[pin_project::pin_project]
struct ChildrenGroup {
    /// Tracks what [`PartialRenderer::compute_dirty_regions`] reads of the group: the geometries,
    /// the models of repeaters and the trackers of the items. It only knows the tracker of an item
    /// that is drawn for the first time after another visit, hence `revisit`.
    #[pin]
    tracker: PropertyTracker,
    /// [`ComputeDirtyRegionState::transform_to_screen`] of the last visit.
    transform_to_screen: Cell<ItemTransform>,
    /// [`ComputeDirtyRegionState::clipped`] of the last visit.
    clipped: Cell<LogicalRect>,
    /// See [`FoundInVisit::own`].
    own: Cell<LogicalRect>,
    /// See [`FoundInVisit::all`]. Or more than that, for a new group.
    all: Cell<LogicalRect>,
    /// See [`FoundInVisit::reach`]. What clips the group itself is left out, as that can change
    /// without the group.
    reach: Cell<LogicalRect>,
    /// The next pass has to visit the group even if the tracker isn't dirty.
    revisit: Cell<bool>,
    /// [`PartialRenderer::unregistered`] when the drawing of the group began.
    unregistered_before: Cell<usize>,
}

impl ChildrenGroup {
    /// Below an item with fewer items there is no group, because it would cost more than it saves.
    /// Other groups in it count as one.
    const MIN_COUNT: usize = 16;

    /// A group whose items were just visited without it.
    fn new(state: &ComputeDirtyRegionState) -> Pin<Rc<Self>> {
        Rc::pin(Self {
            tracker: PropertyTracker::default(),
            transform_to_screen: Cell::new(state.transform_to_screen),
            clipped: Cell::new(state.clipped),
            own: Default::default(),
            // None of the items shows beyond that.
            all: Cell::new(state.clipped),
            reach: Cell::new(everywhere()),
            revisit: Cell::new(true),
            unregistered_before: Default::default(),
        })
    }

    /// Whether a visit would find nothing to repaint, and the same as the last one.
    fn is_unchanged(&self, state: &ComputeDirtyRegionState) -> bool {
        !self.tracker.is_dirty()
            && !self.revisit.get()
            && !state.must_refresh_children
            && state.transform_to_screen == state.old_transform_to_screen
            && state.transform_to_screen == self.transform_to_screen.get()
            && state.clipped == self.clipped.get()
    }
}

crate::thread_local! {
    /// The groups that were looked at for the picture, with [`crate::CHECK_SKIPPED_VISITS`].
    static CHECKED_GROUPS: RefCell<alloc::vec::Vec<Pin<Rc<ChildrenGroup>>>> = Default::default()
}

/// Panics if what a group has read changed after its visit, while the picture was drawn: its
/// tracker would stay dirty, and not tell the window of later changes. Call this once the picture
/// is drawn, with [`crate::CHECK_SKIPPED_VISITS`].
pub(crate) fn check_groups_after_drawing() {
    for group in CHECKED_GROUPS.with(|groups| groups.take()) {
        assert!(!group.tracker.is_dirty(), "Something changed while the picture was drawn");
    }
}

/// What an item passes on to its children in [`PartialRenderer::compute_dirty_regions`].
#[derive(Clone, Copy)]
struct ComputeDirtyRegionState {
    transform_to_screen: ItemTransform,
    old_transform_to_screen: ItemTransform,
    clipped: LogicalRect,
    /// What the items of the innermost [`ChildrenGroup`] that clip their children leave of the
    /// window for the pointer.
    reachable: LogicalRect,
    must_refresh_children: bool,
    /// Depth of the item in the tree, used to index [`DirtyRegionVisit::sibling_counters`].
    depth: usize,
}

impl ComputeDirtyRegionState {
    /// Adjust transform_to_screen and old_transform_to_screen to map from item coordinates
    /// to the screen when using it on a child, specified by its children transform.
    fn adjust_transforms_for_child(
        &mut self,
        children_transform: &ItemTransform,
        old_children_transform: &ItemTransform,
    ) {
        self.transform_to_screen = children_transform.then(&self.transform_to_screen);
        self.old_transform_to_screen = old_children_transform.then(&self.old_transform_to_screen);
    }
}

/// What [`PartialRenderer::compute_dirty_regions`] keeps while it visits a component.
#[derive(Default)]
struct DirtyRegionVisit {
    /// Two counters per tree depth to give each item its rank among its z-ordered siblings.
    /// `.0` counts every visited item and is what gets stored in the cache entry; `.1`
    /// counts only the items that already have a cache entry and is what the stored rank
    /// is compared against. New items are skipped in the comparison rank so that an
    /// appearing sibling does not shift the ranks of the existing items (their overlap
    /// with the new sibling is covered by the new item's own dirty rect), while two
    /// existing items can never trade places without at least one comparison rank
    /// changing.
    sibling_counters: alloc::vec::Vec<(u16, u16)>,
    /// What was found so far in the innermost [`ChildrenGroup`] that is visited.
    found: FoundInVisit,
}

#[derive(Default)]
struct FoundInVisit {
    /// The union of the clipped screen-space regions of the items of the same ItemTree.
    own: LogicalRect,
    /// The same with everything in nested trees.
    all: LogicalRect,
    /// The union of the screen-space rectangles in which the pointer can be over an item, with
    /// everything in nested trees.
    reach: LogicalRect,
    /// How many items were visited. A [`ChildrenGroup`] counts as one.
    count: usize,
    /// Something is repainted, or has to be looked at for each frame.
    revisit: bool,
}

/// The cache that needs to be held by the Window for the partial rendering
struct PartialRendererCache {
    slab: slab::Slab<PartialRenderingCachedData>,
    generation: usize,
    /// Per ItemTree (keyed by its instance pointer), the union of the clipped screen-space
    /// regions of the tree's own items, as of the tree's last visit by
    /// [`PartialRenderer::compute_dirty_regions`]. Nested trees have their own entry.
    /// When a tree is destroyed, this is the region that needs to be repainted
    /// (see [`PartialRenderingState::free_graphics_resources`]).
    tree_screen_rects: alloc::collections::BTreeMap<usize, LogicalRect>,
}

impl Default for PartialRendererCache {
    fn default() -> Self {
        Self { slab: Default::default(), generation: 1, tree_screen_rects: Default::default() }
    }
}

impl PartialRendererCache {
    /// Returns the generation of the cache. The generation starts at 1 and is increased
    /// whenever the cache is cleared, for example when the GL context is lost.
    pub fn generation(&self) -> usize {
        self.generation
    }

    /// Retrieves a mutable reference to the cached graphics data at index.
    pub fn get_mut(&mut self, index: usize) -> Option<&mut PartialRenderingCachedData> {
        self.slab.get_mut(index)
    }

    /// Inserts data into the cache and returns the index for retrieval later.
    pub fn insert(&mut self, data: PartialRenderingCachedData) -> usize {
        self.slab.insert(data)
    }

    /// Removes the cached graphics data at the given index.
    pub fn remove(&mut self, index: usize) -> PartialRenderingCachedData {
        self.slab.remove(index)
    }

    /// Removes all entries from the cache and increases the cache's generation count, so
    /// that stale index access can be avoided.
    pub fn clear(&mut self) {
        self.slab.clear();
        self.generation += 1;
        self.tree_screen_rects.clear();
    }
}

/// A region composed of a few rectangles that need to be redrawn.
#[derive(Default, Clone)]
pub struct DirtyRegion {
    rectangles: [euclid::Box2D<Coord, LogicalPx>; Self::MAX_COUNT],
    count: usize,
}

impl core::fmt::Debug for DirtyRegion {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:?}", &self.rectangles[..self.count])
    }
}

impl DirtyRegion {
    /// The maximum number of rectangles that can be stored in a DirtyRegion
    pub const MAX_COUNT: usize = 3;

    /// An iterator over the part of the region (they can overlap)
    pub fn iter(&self) -> impl Iterator<Item = euclid::Box2D<Coord, LogicalPx>> + '_ {
        (0..self.count).map(|x| self.rectangles[x])
    }

    /// Add a rectangle to the region.
    ///
    /// Note that if the region becomes too complex, it might be simplified by being bigger than the actual union.
    pub fn add_rect(&mut self, rect: LogicalRect) {
        self.add_box(rect.to_box2d());
    }

    /// Add a box to the region
    ///
    /// Note that if the region becomes too complex, it might be simplified by being bigger than the actual union.
    pub fn add_box(&mut self, b: euclid::Box2D<Coord, LogicalPx>) {
        if b.is_empty() {
            return;
        }
        let mut i = 0;
        while i < self.count {
            let r = &self.rectangles[i];
            if r.contains_box(&b) {
                // the rectangle is already in the union
                return;
            } else if b.contains_box(r) {
                self.rectangles.swap(i, self.count - 1);
                self.count -= 1;
                continue;
            }
            i += 1;
        }

        if self.count < Self::MAX_COUNT {
            self.rectangles[self.count] = b;
            self.count += 1;
            return;
        }

        // The region is full. Of its rectangles and the new one, join the two whose union covers
        // the least area that neither of them asked for. Joining only the new one with another
        // would stretch over everything between them when it lies far from all the others.
        let mut all = [b; Self::MAX_COUNT + 1];
        all[..Self::MAX_COUNT].copy_from_slice(&self.rectangles);
        let waste =
            |i: usize, j: usize| all[i].union(&all[j]).area() - all[i].area() - all[j].area();
        let (mut first, mut second) = (0, 1);
        for i in 0..all.len() {
            for j in i + 1..all.len() {
                if waste(i, j) < waste(first, second) {
                    (first, second) = (i, j);
                }
            }
        }
        self.count = 0;
        for (i, r) in all.iter().enumerate() {
            if i != first && i != second {
                self.rectangles[self.count] = *r;
                self.count += 1;
            }
        }
        // There is room again, and the union may hold one of the others.
        self.add_box(all[first].union(&all[second]));
    }

    /// Make an union of two regions.
    ///
    /// Note that if the region becomes too complex, it might be simplified by being bigger than the actual union
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let mut s = self.clone();
        for o in other.iter() {
            s.add_box(o)
        }
        s
    }

    /// Bounding rectangle of the region.
    #[must_use]
    pub fn bounding_rect(&self) -> LogicalRect {
        self.iter().reduce(|a, b| a.union(&b)).map(|r| r.to_rect()).unwrap_or_default()
    }

    /// Intersection of a region and a rectangle.
    #[must_use]
    pub fn intersection(&self, other: LogicalRect) -> DirtyRegion {
        let mut ret = self.clone();
        let other = other.to_box2d();
        let mut i = 0;
        while i < ret.count {
            if let Some(x) = ret.rectangles[i].intersection(&other) {
                ret.rectangles[i] = x;
            } else {
                ret.count -= 1;
                ret.rectangles.swap(i, ret.count);
                continue;
            }
            i += 1;
        }
        ret
    }

    fn draw_intersects(&self, clipped_geom: LogicalRect) -> bool {
        let b = clipped_geom.to_box2d();
        self.iter().any(|r| r.intersects(&b))
    }
}

impl From<LogicalRect> for DirtyRegion {
    fn from(value: LogicalRect) -> Self {
        let mut s = Self::default();
        s.add_rect(value);
        s
    }
}

/// This enum describes which parts of the buffer passed to the `SoftwareRenderer` may be re-used to speed up painting.
// FIXME: #[non_exhaustive] #3023
#[derive(PartialEq, Eq, Debug, Clone, Default, Copy)]
pub enum RepaintBufferType {
    #[default]
    /// The full window is always redrawn. No attempt at partial rendering will be made.
    NewBuffer,
    /// Only redraw the parts that have changed since the previous call to render().
    ///
    /// This variant assumes that the same buffer is passed on every call to render() and
    /// that it still contains the previously rendered frame.
    ReusedBuffer,

    /// Redraw the part that have changed since the last two frames were drawn.
    ///
    /// This is used when using double buffering and swapping of the buffers.
    SwappedBuffers,
}

/// Map `rect` (relative to its parent) to screen space through `transform` and clip it
/// to `clip_rect`. Returns `None` when nothing of the rectangle is visible.
fn clipped_screen_rect(
    rect: &LogicalRect,
    transform: &ItemTransform,
    clip_rect: &LogicalRect,
) -> Option<LogicalRect> {
    screen_rect(rect, transform)?.intersection(clip_rect)
}

/// Larger than any window.
fn everywhere() -> LogicalRect {
    LogicalRect::new(
        LogicalPoint::new(-1e9 as Coord, -1e9 as Coord),
        LogicalSize::new(2e9 as Coord, 2e9 as Coord),
    )
}

/// Map `rect` (relative to its parent) to screen space through `transform`.
fn screen_rect(rect: &LogicalRect, transform: &ItemTransform) -> Option<LogicalRect> {
    #[cfg(not(slint_int_coord))]
    if !rect.origin.is_finite() {
        // Account for NaN
        return None;
    }

    if rect.is_empty() {
        return None;
    }
    let rect = rect.cast();
    // Fast path for the common case of a pure translation, so that the per-item,
    // per-frame calls of `compute_dirty_regions` skip the four-corner transform.
    let transformed =
        if (transform.m11, transform.m12, transform.m21, transform.m22) == (1., 0., 0., 1.) {
            rect.translate(euclid::vec2(transform.m31, transform.m32))
        } else {
            transform.outer_transformed_rect(&rect)
        };
    Some(transformed.cast())
}

/// The key of `tree` in [`PartialRendererCache::tree_screen_rects`].
fn tree_key(tree: &ItemTreeRc) -> usize {
    vtable::VRef::as_ptr(ItemTreeRc::borrow(tree)).as_ptr() as usize
}

/// Put this structure in the renderer to help with partial rendering
///
/// This is constructed from a [`PartialRenderingState`]
pub struct PartialRenderer<'a, T> {
    cache: &'a RefCell<PartialRendererCache>,
    /// The region of the screen which is considered dirty and that should be repainted
    pub dirty_region: DirtyRegion,
    /// The actual renderer which the drawing call will be forwarded to
    pub actual_renderer: T,
    /// The window adapter the renderer is rendering into.
    pub window_adapter: Rc<dyn WindowAdapter>,
    /// What each `BackdropBlur` item reads, including the parts outside of its clip,
    /// see [`Self::expand_to_backdrop_blurs`].
    backdrop_blurs: alloc::vec::Vec<LogicalRect>,
    /// Counts the items drawn so far that the groups they are in have to register with another
    /// visit.
    unregistered: Cell<usize>,
}

impl<'a, T: ItemRenderer + ItemRendererFeatures> PartialRenderer<'a, T> {
    /// Create a new PartialRenderer
    fn new(
        cache: &'a RefCell<PartialRendererCache>,
        initial_dirty_region: DirtyRegion,
        actual_renderer: T,
    ) -> Self {
        let window_adapter = actual_renderer.window().window_adapter();
        Self {
            cache,
            dirty_region: initial_dirty_region,
            unregistered: Default::default(),
            actual_renderer,
            window_adapter,
            backdrop_blurs: Default::default(),
        }
    }

    /// Visit the tree of item and compute what are the dirty regions
    pub fn compute_dirty_regions(
        &mut self,
        component: &ItemTreeRc,
        origin: LogicalPoint,
        size: LogicalSize,
    ) {
        let initial_transform = euclid::Transform2D::translation(origin.x as f32, origin.y as f32);
        let state = ComputeDirtyRegionState {
            transform_to_screen: initial_transform,
            old_transform_to_screen: initial_transform,
            clipped: LogicalRect::from_size(size),
            reachable: everywhere(),
            must_refresh_children: false,
            depth: 0,
        };
        self.visit_children(&mut DirtyRegionVisit::default(), component, -1, &state);
    }

    // The next four functions call each other as deep as the items are nested, so what they keep on
    // the stack counts. That is why `check_item` and `visit_group` aren't inlined.

    /// Visits the children of the item `index` of `tree`, or its root for -1.
    fn visit_children(
        &mut self,
        visit: &mut DirtyRegionVisit,
        tree: &ItemTreeRc,
        index: isize,
        state: &ComputeDirtyRegionState,
    ) {
        let mut visitor =
            |tree: &ItemTreeRc, index: u32, item: Pin<ItemRef>| -> VisitChildrenResult {
                self.visit_item(visit, tree, index, item, state);
                VisitChildrenResult::CONTINUE
            };
        vtable::new_vref!(let mut visitor : VRefMut<ItemVisitorVTable> for ItemVisitor = &mut visitor);
        vtable::VRc::borrow_pin(tree).as_ref().visit_children_item(
            index,
            TraversalOrder::BackToFront,
            visitor,
        );
    }

    fn visit_item(
        &mut self,
        visit: &mut DirtyRegionVisit,
        tree: &ItemTreeRc,
        index: u32,
        item: Pin<ItemRef>,
        state: &ComputeDirtyRegionState,
    ) {
        // Entering a tree: rebuild its screen region from this pass's visits.
        let outer_tree = (index == 0).then(|| core::mem::take(&mut visit.found.own));
        if let Some(state) = self.check_item(visit, tree, index, item, state) {
            self.visit_changed_children(visit, tree, index, item, &state);
        }
        if let Some(outer_tree) = outer_tree {
            let own = core::mem::replace(&mut visit.found.own, outer_tree);
            self.cache.borrow_mut().tree_screen_rects.insert(tree_key(tree), own);
        }
    }

    /// Visits the children of `item`, unless they are a [`ChildrenGroup`] in which nothing changed.
    fn visit_changed_children(
        &mut self,
        visit: &mut DirtyRegionVisit,
        tree: &ItemTreeRc,
        index: u32,
        item: Pin<ItemRef>,
        state: &ComputeDirtyRegionState,
    ) {
        let rendering_data = item.cached_rendering_data_offset();
        let group = rendering_data
            .get_entry(&mut self.cache.borrow_mut())
            .and_then(|entry| entry.children.clone());

        let Some(group) = group else {
            let count = visit.found.count;
            self.visit_children(visit, tree, index as isize, state);
            if visit.found.count - count >= ChildrenGroup::MIN_COUNT {
                visit.found.count = count + 1;
                if let Some(entry) = rendering_data.get_entry(&mut self.cache.borrow_mut()) {
                    entry.children = Some(ChildrenGroup::new(state));
                }
            }
            return;
        };

        let unchanged = group.is_unchanged(state);
        let mut changed_meanwhile = false;
        if !unchanged || crate::CHECK_SKIPPED_VISITS {
            let before = (group.own.get(), group.all.get(), group.reach.get());
            changed_meanwhile = self.visit_group(visit, tree, index, state, group.as_ref());
            assert!(
                !unchanged
                    || (!group.revisit.get()
                        && before == (group.own.get(), group.all.get(), group.reach.get())),
                "A change below an item was missed"
            );
        }
        if crate::CHECK_SKIPPED_VISITS {
            CHECKED_GROUPS.with(|groups| groups.borrow_mut().push(group.clone()));
        }
        visit.found.own = visit.found.own.union(&group.own.get());
        visit.found.all = visit.found.all.union(&group.all.get());
        if let Some(reach) = group.reach.get().intersection(&state.reachable) {
            visit.found.reach = visit.found.reach.union(&reach);
        }
        visit.found.revisit |= group.revisit.get();
        visit.found.count += 1;
        let tracker = group.as_ref().project_ref().tracker;
        tracker.register_as_dependency_to_current_binding();
        if changed_meanwhile {
            tracker.mark_dependents_dirty();
        }
    }

    /// Visits everything in `group`. Returns whether something in it changed while that lasted.
    #[inline(never)]
    fn visit_group(
        &mut self,
        visit: &mut DirtyRegionVisit,
        tree: &ItemTreeRc,
        index: u32,
        state: &ComputeDirtyRegionState,
        group: Pin<&ChildrenGroup>,
    ) -> bool {
        let outer = core::mem::take(&mut visit.found);
        let inner = ComputeDirtyRegionState { reachable: everywhere(), ..*state };
        let ((), changed_meanwhile) =
            group.project_ref().tracker.evaluate_and_notice_changes(|| {
                self.visit_children(visit, tree, index as isize, &inner)
            });
        let found = core::mem::replace(&mut visit.found, outer);
        group.transform_to_screen.set(state.transform_to_screen);
        group.clipped.set(state.clipped);
        group.own.set(found.own);
        group.all.set(found.all);
        // The tracker doesn't tell of what changed meanwhile.
        group.reach.set(if changed_meanwhile { everywhere() } else { found.reach });
        group.revisit.set(found.revisit || changed_meanwhile);
        changed_meanwhile
    }

    /// Adds what changed of the item itself to the dirty region. Returns the state for its
    /// children, or `None` if nothing of them shows.
    #[inline(never)]
    fn check_item(
        &mut self,
        visit: &mut DirtyRegionVisit,
        component: &ItemTreeRc,
        index: u32,
        item: Pin<ItemRef>,
        state: &ComputeDirtyRegionState,
    ) -> Option<ComputeDirtyRegionState> {
        let mut new_state = *state;
        let item_rc = ItemRc::new(component.clone(), index);

        let my_sibling_index = {
            let depth = state.depth;
            let counters = &mut visit.sibling_counters;
            if counters.len() <= depth + 1 {
                counters.resize(depth + 2, (0, 0));
            }
            counters[depth + 1] = (0, 0); // this item's children restart at zero
            let idx = counters[depth].0;
            counters[depth].0 = idx.saturating_add(1);
            idx
        };
        new_state.depth = state.depth + 1;

        let geometry = item_rc.geometry();
        // Where the pointer can be over the item, which isn't where the item draws: a `TouchArea`
        // has no bounding rectangle at all.
        let reach = screen_rect(&geometry, &state.transform_to_screen)
            .and_then(|rect| rect.intersection(&state.reachable))
            .unwrap_or_default();
        visit.found.reach = visit.found.reach.union(&reach);

        let new_geom = CachedItemBoundingBoxAndTransform::new::<T>(
            &item_rc,
            &self.window_adapter,
            geometry,
            my_sibling_index,
        );
        if matches!(new_geom, CachedItemBoundingBoxAndTransform::ClipItem { .. }) {
            new_state.reachable = reach;
        }

        // The region the item covers on screen. It is merged into the owning
        // tree's entry in `tree_screen_rects` so that destroying the tree can
        // repaint that region (see `PartialRenderingState::free_graphics_resources`),
        // into that of the group the item is in, and it doubles as the item's
        // current-position dirty rect in the branches below.
        let new_screen_rect = clipped_screen_rect(
            new_geom.bounding_rect(),
            &state.transform_to_screen,
            &state.clipped,
        )
        .unwrap_or_default();

        visit.found.count += 1;
        if !new_screen_rect.is_empty() {
            visit.found.own = visit.found.own.union(&new_screen_rect);
            visit.found.all = visit.found.all.union(&new_screen_rect);
        }

        let rendering_data = item.cached_rendering_data_offset();
        let mut cache = self.cache.borrow_mut();

        if T::SUPPORTS_BACKDROP_BLUR
            && !new_screen_rect.is_empty()
            && ItemRef::downcast_pin::<BackdropBlur>(item).is_some()
            && let Some(sampled) = screen_rect(new_geom.bounding_rect(), &state.transform_to_screen)
        {
            self.backdrop_blurs.push(sampled);
            // They are collected anew for each frame.
            visit.found.revisit = true;
        }

        match rendering_data.get_entry(&mut cache) {
            Some(PartialRenderingCachedData {
                data: cached_geom,
                tracker,
                registered,
                children,
            }) => {
                *registered = false;
                let rendering_dirty = tracker.as_ref().is_some_and(|tr| tr.is_dirty());

                // Repaint when the rank among the previously known siblings changed,
                // in either direction: two items cannot trade places in the stacking
                // order with both comparison ranks unchanged, and since an overlap is
                // within both items' rects, repainting the changed one(s) covers it.
                // Only a decrease is not enough: in a permutation of three or more
                // items a pair can flip while one member keeps its rank and the other
                // only rises. A saturated rank (>65535 siblings) always repaints.
                let comparison_sibling_index = {
                    let counters = &mut visit.sibling_counters;
                    let idx = counters[state.depth].1;
                    counters[state.depth].1 = idx.saturating_add(1);
                    idx
                };
                let old_sibling_index =
                    core::mem::replace(cached_geom.sibling_index(), my_sibling_index);
                let sibling_index_changed =
                    my_sibling_index == u16::MAX || comparison_sibling_index != old_sibling_index;
                new_state.must_refresh_children |= sibling_index_changed;

                if let Some(opacity) = ItemRef::downcast_pin::<Opacity>(item)
                    && let Some(tracker) = tracker.as_ref().filter(|tracker| !tracker.is_dirty())
                    && crate::properties::evaluate_no_tracking(|| opacity.opacity()) == 0.
                {
                    // Nothing below the item was painted since its opacity became 0, and nothing
                    // will be. The trackers down there would stay dirty, as only painting
                    // evaluates them. When the opacity changes, everything there is refreshed.
                    *cached_geom = new_geom;
                    tracker.as_ref().register_as_dependency_to_current_binding();
                    *registered = tracker.has_dependencies();
                    *children = None;
                    // The pointer still reaches what is down there, wherever that is.
                    visit.found.reach = visit.found.reach.union(&state.reachable);
                    return None;
                }

                let geometry_changed = !cached_geom.same_geometry(&new_geom);
                if ItemRef::downcast_pin::<Clip>(item).is_some()
                    || ItemRef::downcast_pin::<Opacity>(item).is_some()
                {
                    // When the opacity or the clip change, this will impact all the children, including
                    // the ones outside the element, regardless if they are themselves dirty or not.
                    new_state.must_refresh_children |= rendering_dirty || geometry_changed;

                    if rendering_dirty {
                        // Destroy the tracker as we we might not re-render this clipped item but it would stay dirty
                        *tracker = None;
                    }
                }

                if geometry_changed {
                    let old_transform = cached_geom.transform();
                    self.mark_dirty_rect(
                        &mut visit.found,
                        cached_geom.bounding_rect(),
                        state.old_transform_to_screen,
                        &state.clipped,
                    );
                    self.mark_dirty(&mut visit.found, new_screen_rect);

                    new_state.adjust_transforms_for_child(&new_geom.transform(), &old_transform);

                    *cached_geom = new_geom;

                    return Some(new_state);
                }

                new_state.adjust_transforms_for_child(
                    &cached_geom.transform(),
                    &cached_geom.transform(),
                );

                let moved = state.must_refresh_children
                    || sibling_index_changed
                    || new_state.transform_to_screen != new_state.old_transform_to_screen;

                if rendering_dirty {
                    self.mark_dirty(&mut visit.found, new_screen_rect);
                    if moved {
                        self.mark_dirty_rect(
                            &mut visit.found,
                            cached_geom.bounding_rect(),
                            state.old_transform_to_screen,
                            &state.clipped,
                        );
                    }

                    Some(new_state)
                } else {
                    if moved {
                        self.mark_dirty_rect(
                            &mut visit.found,
                            cached_geom.bounding_rect(),
                            state.old_transform_to_screen,
                            &state.clipped,
                        );
                        self.mark_dirty(&mut visit.found, new_screen_rect);
                    } else if let Some(tr) = &tracker {
                        tr.as_ref().register_as_dependency_to_current_binding();
                        *registered = tr.has_dependencies();
                    }

                    if let CachedItemBoundingBoxAndTransform::ClipItem { geometry, .. } =
                        &cached_geom
                    {
                        new_state.clipped = new_state
                            .clipped
                            .intersection(
                                &state
                                    .transform_to_screen
                                    .outer_transformed_rect(&geometry.cast())
                                    .cast()
                                    .union(
                                        &state
                                            .old_transform_to_screen
                                            .outer_transformed_rect(&geometry.cast())
                                            .cast(),
                                    ),
                            )
                            .unwrap_or_default();
                        if new_state.clipped.is_empty() {
                            // The children may be anywhere when they show again.
                            *children = None;
                            return None;
                        }
                    }
                    Some(new_state)
                }
            }
            None => {
                let cache_entry = PartialRenderingCachedData::new(new_geom.clone());
                rendering_data.cache_index.set(cache.insert(cache_entry));
                rendering_data.cache_generation.set(cache.generation());

                new_state.adjust_transforms_for_child(&new_geom.transform(), &new_geom.transform());

                if let CachedItemBoundingBoxAndTransform::ClipItem { geometry, .. } = new_geom {
                    new_state.clipped = new_state
                        .clipped
                        .intersection(
                            &state
                                .transform_to_screen
                                .outer_transformed_rect(&geometry.cast())
                                .cast(),
                        )
                        .unwrap_or_default();
                }

                self.mark_dirty(&mut visit.found, new_screen_rect);
                if new_state.clipped.is_empty() { None } else { Some(new_state) }
            }
        }
    }

    /// Adds everything that each backdrop blur reading from `region` reads,
    /// because a blur changes as a whole when anything beneath it changes,
    /// and it must read the same freshly drawn pixels as in a full redraw.
    fn expand_to_backdrop_blurs(&self, mut region: DirtyRegion) -> DirtyRegion {
        let mut blurs = self.backdrop_blurs.clone();
        while let Some(index) = blurs.iter().position(|sampled| region.draw_intersects(*sampled)) {
            region.add_rect(blurs.swap_remove(index));
        }
        region
    }

    fn mark_dirty(&mut self, found: &mut FoundInVisit, screen_rect: LogicalRect) {
        if !screen_rect.is_empty() {
            self.dirty_region.add_rect(screen_rect);
            found.revisit = true;
        }
    }

    fn mark_dirty_rect(
        &mut self,
        found: &mut FoundInVisit,
        rect: &LogicalRect,
        transform: ItemTransform,
        clip_rect: &LogicalRect,
    ) {
        if let Some(rect) = clipped_screen_rect(rect, &transform, clip_rect) {
            self.mark_dirty(found, rect);
        }
    }

    fn do_rendering(
        cache: &RefCell<PartialRendererCache>,
        rendering_data: &CachedRenderingData,
        unregistered: &Cell<usize>,
        item_rc: &ItemRc,
        render_fn: impl FnOnce(),
    ) {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = rendering_data.get_entry(&mut cache) {
            let first = entry.tracker.is_none();
            let tracker =
                entry.tracker.get_or_insert_with(|| Box::pin(PropertyTracker::default())).as_ref();
            tracker.evaluate(render_fn);
            if first || (!entry.registered && tracker.has_dependencies()) {
                unregistered.set(unregistered.get() + 1);
            }
        } else {
            // This item was created between the computation of the dirty region and the actual rendering.
            // Register a dependency to the geometry since this wasn't done before
            item_rc.geometry();
            unregistered.set(unregistered.get() + 1);
            render_fn();
        }
    }

    /// Move the actual renderer
    pub fn into_inner(self) -> T {
        self.actual_renderer
    }

    /// Whether an item with this bounding rect is visible in the clip and dirty region.
    fn item_is_drawn(&self, item_bounding_rect: &LogicalRect) -> bool {
        self.get_current_clip().intersection(item_bounding_rect).is_some_and(|clipped_geom| {
            let screen_geom =
                self.current_transform().outer_transformed_rect(&clipped_geom.cast()).cast();
            self.dirty_region.draw_intersects(screen_geom)
        })
    }
}

macro_rules! forward_rendering_call {
    (fn $fn:ident($Ty:ty) $(-> $Ret:ty)?) => {
        fn $fn(&mut self, obj: Pin<&$Ty>, item_rc: &ItemRc, size: LogicalSize) $(-> $Ret)? {
            let mut ret = None;
            Self::do_rendering(&self.cache, &obj.cached_rendering_data, &self.unregistered, item_rc, || {
                ret = Some(self.actual_renderer.$fn(obj, item_rc, size));
            });
            ret.unwrap_or_default()
        }
    };
}

macro_rules! forward_rendering_call2 {
    (fn $fn:ident($Ty:ty) $(-> $Ret:ty)?) => {
        fn $fn(&mut self, obj: Pin<&$Ty>, item_rc: &ItemRc, size: LogicalSize, cache: &CachedRenderingData) $(-> $Ret)? {
            let mut ret = None;
            Self::do_rendering(&self.cache, &cache, &self.unregistered, item_rc, || {
                ret = Some(self.actual_renderer.$fn(obj, item_rc, size, &cache));
            });
            ret.unwrap_or_default()
        }
    };
}

impl<T: ItemRenderer + ItemRendererFeatures> ItemRenderer for PartialRenderer<'_, T> {
    fn enters_children(&mut self, item: Pin<ItemRef>) -> bool {
        let mut cache = self.cache.borrow_mut();
        let entry = item.cached_rendering_data_offset().get_entry(&mut cache);
        let Some(group) = entry.and_then(|entry| entry.children.as_ref()) else { return true };
        // The rectangle is right: compute_dirty_regions() visited the group unless it was
        // unchanged, or nothing of it can be seen.
        let enters = self.dirty_region.draw_intersects(group.all.get());
        if enters {
            group.unregistered_before.set(self.unregistered.get());
        }
        enters
    }

    fn leaves_children(&mut self, item: Pin<ItemRef>) {
        let mut cache = self.cache.borrow_mut();
        let entry = item.cached_rendering_data_offset().get_entry(&mut cache);
        if let Some(group) = entry.and_then(|entry| entry.children.as_ref())
            && group.unregistered_before.get() != self.unregistered.get()
        {
            group.revisit.set(true);
        }
    }

    fn filter_item(
        &mut self,
        item_rc: &ItemRc,
        window_adapter: &Rc<dyn WindowAdapter>,
    ) -> (bool, LogicalPoint, Option<LogicalSize>) {
        let item = item_rc.borrow();
        let rendering_data = item.cached_rendering_data_offset();

        // The entry is fresh: compute_dirty_regions() refreshes it every frame.
        let cached = {
            let mut cache = self.cache.borrow_mut();
            rendering_data.get_entry(&mut cache).map(|e| {
                let draw = self.item_is_drawn(e.data.bounding_rect());
                let offset = match &e.data {
                    CachedItemBoundingBoxAndTransform::RegularItem { offset, .. } => Some(*offset),
                    _ => None,
                };
                (draw, offset)
            })
        };

        // Items that are not drawn only need their origin; this skips e.g. shaping off-screen text.
        if let Some((false, Some(offset))) = cached {
            return (false, offset.to_point(), None);
        }

        // Query untracked, as the bounding rect calculation already registers a dependency on the geometry.
        let item_geometry = crate::properties::evaluate_no_tracking(|| item_rc.geometry());
        let draw = cached.map(|(draw, _)| draw).unwrap_or_else(|| {
            // The item was created between the computation of the dirty region and the
            // actual rendering.
            self.unregistered.set(self.unregistered.get() + 1);
            self.item_is_drawn(&item_rc.bounding_rect(&item_geometry, window_adapter))
        });

        (draw, item_geometry.origin, Some(item_geometry.size))
    }

    forward_rendering_call2!(fn draw_rectangle(dyn RenderRectangle));
    forward_rendering_call2!(fn draw_border_rectangle(dyn RenderBorderRectangle));
    forward_rendering_call2!(fn draw_window_background(dyn RenderRectangle));
    forward_rendering_call2!(fn draw_image(dyn RenderImage));
    forward_rendering_call2!(fn draw_text(dyn RenderText));
    forward_rendering_call!(fn draw_text_input(TextInput));
    #[cfg(feature = "path")]
    forward_rendering_call!(fn draw_path(Path));
    forward_rendering_call!(fn draw_box_shadow(BoxShadow));
    forward_rendering_call!(fn draw_backdrop_blur(BackdropBlur));

    forward_rendering_call!(fn visit_clip(Clip) -> RenderingResult);
    forward_rendering_call!(fn visit_opacity(Opacity) -> RenderingResult);
    forward_rendering_call!(fn visit_layer(Layer) -> RenderingResult);

    fn combine_clip(&mut self, rect: LogicalRect, radius: LogicalBorderRadius) -> bool {
        self.actual_renderer.combine_clip(rect, radius)
    }

    fn get_current_clip(&self) -> LogicalRect {
        self.actual_renderer.get_current_clip()
    }

    fn translate(&mut self, distance: LogicalVector) {
        self.actual_renderer.translate(distance)
    }
    fn current_transform(&self) -> ItemTransform {
        self.actual_renderer.current_transform()
    }

    fn rotate(&mut self, angle_in_degrees: f32) {
        self.actual_renderer.rotate(angle_in_degrees)
    }

    fn scale(&mut self, x_factor: f32, y_factor: f32) {
        self.actual_renderer.scale(x_factor, y_factor)
    }

    fn apply_opacity(&mut self, opacity: f32) {
        self.actual_renderer.apply_opacity(opacity)
    }

    fn global_alpha_transparent(&self) -> bool {
        self.actual_renderer.global_alpha_transparent()
    }

    fn save_state(&mut self) {
        self.actual_renderer.save_state()
    }

    fn restore_state(&mut self) {
        self.actual_renderer.restore_state()
    }

    fn scale_factor(&self) -> ScaleFactor {
        self.actual_renderer.scale_factor()
    }

    fn draw_cached_pixmap(
        &mut self,
        item_rc: &ItemRc,
        update_fn: &dyn Fn(&mut dyn FnMut(u32, u32, &[u8])),
    ) {
        self.actual_renderer.draw_cached_pixmap(item_rc, update_fn)
    }

    fn draw_string(&mut self, string: &str, color: crate::Color) {
        self.actual_renderer.draw_string(string, color)
    }

    fn draw_image_direct(&mut self, image: crate::graphics::image::Image) {
        self.actual_renderer.draw_image_direct(image)
    }

    fn window(&self) -> &crate::window::WindowInner {
        self.actual_renderer.window()
    }

    fn as_any(&mut self) -> Option<&mut dyn core::any::Any> {
        self.actual_renderer.as_any()
    }
}

/// This struct holds the state of the partial renderer between different frames, in particular the cache of the bounding rect
/// of each item. This permits a more fine-grained computation of the region that needs to be repainted.
#[derive(Default)]
pub struct PartialRenderingState {
    partial_cache: RefCell<PartialRendererCache>,
    /// This is the area which we are going to redraw in the next frame, no matter if the items are dirty or not
    force_dirty: RefCell<DirtyRegion>,
    /// Force a redraw in the next frame, no matter what's dirty. Use only as a last resort.
    force_screen_refresh: Cell<bool>,
}

impl PartialRenderingState {
    /// Creates a partial renderer that's initialized with the partial rendering caches maintained in this state structure.
    /// Call [`Self::apply_dirty_region`] after this function to compute the correct partial rendering region.
    pub fn create_partial_renderer<T: ItemRenderer + ItemRendererFeatures>(
        &self,
        renderer: T,
    ) -> PartialRenderer<'_, T> {
        PartialRenderer::new(&self.partial_cache, DirtyRegion::default(), renderer)
    }

    /// Whether the pointer is over nothing below `item`, see
    /// [`RendererSealed::pointer_is_outside_of_children`](crate::renderer::RendererSealed::pointer_is_outside_of_children).
    ///
    /// Whether the group has to be visited again before the next picture doesn't matter for this.
    /// That is so when something in it is repainted, but then its geometries were read as well,
    /// so the tracker tells when one of them changes.
    pub fn pointer_is_outside_of_children(
        &self,
        item: Pin<ItemRef>,
        in_window: LogicalPoint,
        in_item: LogicalPoint,
    ) -> bool {
        let Ok(mut cache) = self.partial_cache.try_borrow_mut() else { return false };
        let entry = item.cached_rendering_data_offset().get_entry(&mut cache);
        let Some(group) = entry.and_then(|entry| entry.children.as_ref()) else { return false };
        if group.tracker.is_dirty() {
            return false;
        }
        // An item around the group may have moved it since. That doesn't mark the group.
        let there = group.transform_to_screen.get().transform_point(in_item.cast());
        let moved = there - in_window.cast();
        const TOLERANCE: f32 = 0.25;
        if !(moved.x.abs() < TOLERANCE && moved.y.abs() < TOLERANCE) {
            return false;
        }
        // The position is rounded differently on both ways, and some items take their edge as well.
        !group.reach.get().inflate(1 as Coord, 1 as Coord).contains(in_window)
    }

    /// Compute the correct partial rendering region based on the components to be drawn, the bounding rectangles of
    /// changes items within, and the current repaint buffer type. Returns the computed dirty region just for this frame.
    /// The provided buffer_dirty_region specifies which area of the buffer is known to *additionally* require repainting,
    /// where `None` means that buffer is not known to be dirty beyond what applies to this frame (reused buffer).
    pub fn apply_dirty_region<T: ItemRenderer + ItemRendererFeatures>(
        &self,
        partial_renderer: &mut PartialRenderer<'_, T>,
        components: &[(ItemTreeWeak, LogicalPoint)],
        logical_window_size: LogicalSize,
        dirty_region_of_existing_buffer: Option<DirtyRegion>,
    ) -> DirtyRegion {
        for (component, origin) in components {
            if let Some(component) = crate::item_tree::ItemTreeWeak::upgrade(component) {
                partial_renderer.compute_dirty_regions(&component, *origin, logical_window_size);
            }
        }

        let screen_region = LogicalRect::from_size(logical_window_size);

        // Collect the regions accumulated in `force_dirty` (destroyed item trees,
        // `mark_dirty_region` calls) only now: repeater instances are dropped by
        // `ensure_tree_instantiated` inside `draw_contents`, after the partial renderer
        // for the frame was already created.
        partial_renderer.dirty_region =
            partial_renderer.dirty_region.union(&self.force_dirty.take());

        if self.force_screen_refresh.take() {
            partial_renderer.dirty_region = screen_region.into();
        }

        let region_to_repaint =
            partial_renderer.expand_to_backdrop_blurs(partial_renderer.dirty_region.clone());

        partial_renderer.dirty_region = match dirty_region_of_existing_buffer {
            Some(dirty_region) => {
                partial_renderer.expand_to_backdrop_blurs(region_to_repaint.union(&dirty_region))
            }
            None => region_to_repaint.clone(),
        }
        .intersection(screen_region);

        region_to_repaint
    }

    /// Add the specified region to the list of regions to include in the next rendering.
    pub fn mark_dirty_region(&self, region: DirtyRegion) {
        self.force_dirty.replace_with(|r| r.union(&region));
    }

    /// Call this from your renderer's `free_graphics_resources` function to ensure that the cached item geometries
    /// are cleared for the destroyed items in the item tree, and that the screen region the tree
    /// covered is repainted in the next frame.
    pub fn free_graphics_resources(
        &self,
        component: crate::item_tree::ItemTreeRef,
        items: &mut dyn Iterator<Item = Pin<ItemRef<'_>>>,
    ) {
        let mut cache = self.partial_cache.borrow_mut();

        let tree_key = vtable::VRef::as_ptr(component).as_ptr() as usize;
        if let Some(rect) = cache.tree_screen_rects.remove(&tree_key) {
            self.force_dirty.borrow_mut().add_rect(rect);
        }

        for item in items {
            item.cached_rendering_data_offset().release(&mut cache);
        }
    }

    /// Clears the partial rendering cache. Use this for example when the entire underlying window surface changes.
    pub fn clear_cache(&self) {
        self.partial_cache.borrow_mut().clear();
    }

    /// Force re-rendering of the entire window region the next time a partial renderer is created.
    pub fn force_screen_refresh(&self) {
        self.force_screen_refresh.set(true);
    }
}

#[test]
fn dirty_region_ignores_empty_rects() {
    // `compute_dirty_regions` feeds the empty rect of an invisible item into
    // `add_rect`; it must not drag the region towards the empty rect's origin.
    let mut region = DirtyRegion::default();
    region.add_rect(LogicalRect::default());
    assert_eq!(region.iter().count(), 0);
    let real = LogicalRect::new(LogicalPoint::new(10., 10.), LogicalSize::new(16., 16.));
    region.add_rect(real);
    region.add_rect(LogicalRect::default());
    assert_eq!(region.bounding_rect(), real);
}

#[test]
fn dirty_region_no_intersection() {
    let mut region = DirtyRegion::default();
    region.add_rect(LogicalRect::new(LogicalPoint::new(10., 10.), LogicalSize::new(16., 16.)));
    region.add_rect(LogicalRect::new(LogicalPoint::new(100., 100.), LogicalSize::new(16., 16.)));
    region.add_rect(LogicalRect::new(LogicalPoint::new(200., 100.), LogicalSize::new(16., 16.)));
    let i = region
        .intersection(LogicalRect::new(LogicalPoint::new(50., 50.), LogicalSize::new(10., 10.)));
    assert_eq!(i.iter().count(), 0);
}

#[test]
fn dirty_region_joins_the_nearest_rectangles() {
    let rect = |x, y, w, h| LogicalRect::new(LogicalPoint::new(x, y), LogicalSize::new(w, h));
    let far = [rect(0., 0., 10., 10.), rect(0., 700., 10., 10.)];
    let near = [rect(500., 100., 100., 10.), rect(500., 112., 100., 10.)];
    let all = [far[0], far[1], near[0], near[1]];
    // Whatever the order, only the two near ones are joined.
    for start in 0..all.len() {
        let mut region = DirtyRegion::default();
        for i in 0..all.len() {
            region.add_rect(all[(start + i) % all.len()]);
        }
        assert_eq!(region.iter().count(), DirtyRegion::MAX_COUNT);
        let boxes: alloc::vec::Vec<_> = region.iter().map(|b| b.to_rect()).collect();
        assert!(boxes.contains(&far[0]) && boxes.contains(&far[1]), "{boxes:?}");
        assert!(boxes.contains(&rect(500., 100., 100., 22.)), "{boxes:?}");
    }
}

#[test]
fn dirty_region_covers_all_that_was_added() {
    let mut seed = 7u32;
    let mut next = |max: u32| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        ((seed >> 8) % max) as Coord
    };
    for _ in 0..2000 {
        let mut region = DirtyRegion::default();
        let mut added = alloc::vec::Vec::new();
        for _ in 0..8 {
            let origin = LogicalPoint::new(next(1000), next(800));
            let r = LogicalRect::new(origin, LogicalSize::new(next(300) + 1., next(200) + 1.));
            region.add_rect(r);
            added.push(r.to_box2d());
        }
        assert!(region.iter().count() <= DirtyRegion::MAX_COUNT);
        for b in added {
            assert!(region.iter().any(|r| r.contains_box(&b)));
        }
    }
}
