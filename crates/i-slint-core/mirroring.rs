// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Shows an interface that is written from left to right the other way around, for languages that
//! read from right to left.
//!
//! `.slint` files and layouts go on counting from the leading edge, as if everything went from
//! left to right. [`ItemRc::geometry`] changes the sides over, and painting, hit testing,
//! clipping, repainting and accessibility all take places from there. What `.slint` code sees
//! stays in its own terms, such as the pointer's place in an item, how far content is scrolled,
//! the arrow keys, `absolute-position`, the safe area and where a popup opens. `FlowDirection` in
//! WPF and mirrored windows in Windows work the same way.
//!
//! Some parts count from the left in every language, such as a page that the application lays out
//! itself. An element with `cache-rendering-hint: false` keeps the sides of all that is inside it.
//! That is the property's default, so other versions of Slint take such an element as well and
//! nothing else has a reason to set it.

use crate::Coord;
use crate::graphics::{Brush, LinearGradientBrush};
use crate::input::key_codes::Key;
use crate::item_tree::{
    ItemRc, ItemTreeNode, ItemTreeRc, ItemTreeRef, ItemTreeWeak, ParentItemTraversalMode,
};
use crate::items::{ImageHorizontalAlignment, ItemRef, KeyEvent, Layer, TextHorizontalAlignment};
use crate::lengths::{LogicalBorderRadius, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize};
use crate::properties::{Property, evaluate_no_tracking};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};

/// Set for good once any thread goes from right to left. The direction is read for every item that
/// is drawn, and a thread's own value takes a function call on Android.
static ANY_RIGHT_TO_LEFT: AtomicBool = AtomicBool::new(false);

crate::thread_local! {
    static RIGHT_TO_LEFT: Cell<bool> = const { Cell::new(false) };
    /// The same for what has to start afresh when the direction changes. Reading a place doesn't
    /// register here, as that would cost memory for every item.
    static TRACKED_DIRECTION: Pin<Box<Property<bool>>> = Box::pin(Property::new(false));
    /// See [`mirrored_width`].
    static MIRRORED_WIDTH: Cell<Option<Coord>> = const { Cell::new(None) };
    /// By the address of the tree. From left to right it's only for texts of several lines.
    static KNOWN_TREES: RefCell<KnownTrees> = RefCell::new(KnownTrees::default());
}

/// Sets the direction of all windows of this thread. Those that show draw themselves again.
pub fn set_right_to_left(right_to_left: bool) {
    if is_right_to_left() == right_to_left {
        return;
    }
    replace_direction(right_to_left);
    TRACKED_DIRECTION.with(|direction| direction.as_ref().get_ref().set(right_to_left));
    // Translated texts hold marks that depend on it
    if let Some(context) = crate::SlintContext::current() {
        context.mark_translations_dirty();
    }
}

/// Whether the interface goes from right to left.
#[inline]
pub fn is_right_to_left() -> bool {
    ANY_RIGHT_TO_LEFT.load(Ordering::Relaxed) && RIGHT_TO_LEFT.with(Cell::get)
}

/// Returns the one before.
fn replace_direction(right_to_left: bool) -> bool {
    if right_to_left {
        ANY_RIGHT_TO_LEFT.store(true, Ordering::Relaxed);
    }
    RIGHT_TO_LEFT.with(|direction| direction.replace(right_to_left))
}

/// Puts texts together in that direction, such as on a thread that has no windows.
pub fn with_direction<T>(right_to_left: bool, texts: impl FnOnce() -> T) -> T {
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            replace_direction(self.0);
        }
    }
    let _before = Before(replace_direction(right_to_left));
    texts()
}

/// Makes the current property tracker dirty once the direction changes.
pub fn track_direction() {
    TRACKED_DIRECTION.with(|direction| direction.as_ref().register_as_dependency());
}

#[cfg(not(feature = "std"))]
type KnownTrees = alloc::collections::BTreeMap<*const u8, KnownTree>;
#[cfg(feature = "std")]
type KnownTrees =
    std::collections::HashMap<*const u8, KnownTree, core::hash::BuildHasherDefault<AddressHasher>>;

/// Every item that is drawn from right to left asks for its tree, so this is much shorter than the
/// usual hash. That one protects from keys that somebody chose, and these are addresses.
#[cfg(feature = "std")]
#[derive(Default)]
struct AddressHasher(u64);

#[cfg(feature = "std")]
impl core::hash::Hasher for AddressHasher {
    fn write_usize(&mut self, address: usize) {
        let spread = (address as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        // The map looks at both ends, and the lowest bits of an address are always the same
        self.0 = spread ^ (spread >> 32);
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("a pointer is written as a whole");
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

struct KnownTree {
    sides: Sides,
    /// Keeps another tree from coming to the same address, until [`forget_tree`] removes this.
    _tree: ItemTreeWeak,
}

/// Which items of a tree lie in a part that keeps its sides.
enum Sides {
    Mirrored,
    Kept,
    /// By the index of the item.
    KeptIn(Box<[bool]>),
}

impl Sides {
    fn of(tree: &ItemTreeRc) -> Self {
        let parent =
            ItemRc::new_root(tree.clone()).parent_item(ParentItemTraversalMode::StopAtPopups);
        if parent.is_some_and(|parent| parent.keeps_sides()) {
            return Self::Kept;
        }
        let tree = vtable::VRc::borrow_pin(tree);
        let nodes = tree.as_ref().get_item_tree();
        let mut kept = Vec::new();
        for (index, node) in nodes.iter().enumerate() {
            let keeps_sides = matches!(node, ItemTreeNode::Item { .. })
                && ItemRef::downcast_pin::<Layer>(tree.as_ref().get_item_ref(index as u32))
                    .is_some_and(|layer| !layer.cache_rendering_hint());
            if keeps_sides && kept.is_empty() {
                kept.resize(nodes.len(), false);
            }
            if !kept.is_empty() {
                // An item comes after the one it's in
                kept[index] = keeps_sides || index > 0 && kept[node.parent_index() as usize];
            }
        }
        if kept.is_empty() { Self::Mirrored } else { Self::KeptIn(kept.into_boxed_slice()) }
    }

    fn are_kept_in(&self, index: u32) -> bool {
        match self {
            Self::Mirrored => false,
            Self::Kept => true,
            Self::KeptIn(kept) => kept[index as usize],
        }
    }
}

/// Call this when a tree goes away.
pub(crate) fn forget_tree(tree: ItemTreeRef) {
    let address = ItemTreeRef::as_ptr(tree).as_ptr() as *const u8;
    let _ = KNOWN_TREES.try_with(|known| known.borrow_mut().remove(&address));
}

/// Where a popup goes in its window. One that opens in a mirrored item starts at this place with
/// its right edge, however wide it gets.
#[derive(Clone, Copy, Default)]
pub(crate) struct PopupPlace {
    start: LogicalPoint,
    mirrored: bool,
}

impl PopupPlace {
    /// The left edge of a popup of that width.
    pub(crate) fn origin(self, width: Coord) -> LogicalPoint {
        let left = if self.mirrored { self.start.x - width } else { self.start.x };
        LogicalPoint::new(left, self.start.y)
    }
}

impl ItemRc {
    /// Whether places inside this item count from its right edge.
    pub(crate) fn is_mirrored(&self) -> bool {
        is_right_to_left() && !self.keeps_sides()
    }

    /// Whether this item is an element that keeps the sides of what is inside it, or lies in one.
    pub(crate) fn keeps_sides(&self) -> bool {
        let tree = self.item_tree();
        let address = &**tree as *const _ as *const u8;
        let known = KNOWN_TREES.with(|known| {
            known.borrow().get(&address).map(|known| known.sides.are_kept_in(self.index()))
        });
        known.unwrap_or_else(|| {
            let sides = evaluate_no_tracking(|| Sides::of(tree));
            let kept = sides.are_kept_in(self.index());
            let known = KnownTree { sides, _tree: ItemTreeRc::downgrade(tree) };
            KNOWN_TREES.with(|trees| trees.borrow_mut().insert(address, known));
            kept
        })
    }

    /// Changes between a place that counts from the leading edge of this item and the one on the
    /// screen.
    pub(crate) fn mirror_rect(&self, mut rect: LogicalRect) -> LogicalRect {
        if self.is_mirrored() {
            rect.origin.x = self.own_size().width - rect.origin.x - rect.size.width;
        }
        rect
    }

    /// The same for the place of this item in its parent. It isn't inlined, so that
    /// [`Self::geometry`] stays short where everything goes from left to right.
    #[inline(never)]
    pub(crate) fn mirror_in_parent(&self, geometry: LogicalRect) -> LogicalRect {
        match self.parent_item(ParentItemTraversalMode::StopAtPopups) {
            Some(parent) => parent.mirror_rect(geometry),
            None => geometry,
        }
    }

    /// Like [`Self::mirror_rect`] for a point.
    pub(crate) fn mirror_point(&self, point: LogicalPoint) -> LogicalPoint {
        self.mirror_rect(LogicalRect::new(point, LogicalSize::default())).origin
    }

    /// The place of a popup that opens at `place` of this item.
    pub(crate) fn popup_place(&self, place: LogicalPoint) -> PopupPlace {
        let start = self.geometry().origin + self.mirror_point(place).to_vector();
        PopupPlace { start: self.map_to_native_window(start), mirrored: self.is_mirrored() }
    }

    /// The key for `.slint` code of this item, where the left arrow leads back.
    pub(crate) fn mirror_arrow_key(&self, event: &KeyEvent) -> KeyEvent {
        let mut event = event.clone();
        if self.is_mirrored() {
            let mut text = event.text.chars();
            if let (Some(key), None) = (text.next(), text.next()) {
                if key == char::from(Key::LeftArrow) {
                    event.text = Key::RightArrow.into();
                } else if key == char::from(Key::RightArrow) {
                    event.text = Key::LeftArrow.into();
                }
            }
        }
        event
    }

    /// This item's place in its window for `.slint` code, which counts from the leading edge
    /// unless this item keeps its sides.
    pub(crate) fn absolute_position(&self) -> LogicalPoint {
        // The place of an item that keeps its sides is another one in the other direction
        track_direction();
        let geometry = self.geometry();
        if !self.is_mirrored() {
            return self.map_to_window(geometry.origin);
        }
        let corner = LogicalPoint::new(geometry.max_x(), geometry.min_y());
        let mut place = self.map_to_window(corner);
        let mut root = self.clone();
        while let Some(parent) = root.parent_item(ParentItemTraversalMode::StopAtPopups) {
            root = parent;
        }
        place.x = root.own_size().width - place.x;
        place
    }
}

/// The edges of the screen for `.slint` code, where the left one is the leading one.
pub(crate) fn mirror_edges(edges: LogicalEdges) -> LogicalEdges {
    if is_right_to_left() {
        LogicalEdges::new(edges.top, edges.bottom, edges.right, edges.left)
    } else {
        edges
    }
}

/// Runs `draw`, which draws `item` at that width. The item then gives its corners, its gradient
/// and the side of its text or image as they are on the screen. The renderers ask it for those
/// without saying where it is.
pub(crate) fn draw_item<T>(item: &ItemRc, width: Coord, draw: impl FnOnce() -> T) -> T {
    if !is_right_to_left() {
        return draw();
    }
    // An item can draw the ones inside it as part of its own drawing
    let outer =
        MIRRORED_WIDTH.with(|mirrored| mirrored.replace(item.is_mirrored().then_some(width)));
    let result = draw();
    MIRRORED_WIDTH.with(|mirrored| mirrored.set(outer));
    result
}

/// The width of the item that is being drawn, if it is mirrored.
fn mirrored_width() -> Option<Coord> {
    if is_right_to_left() { MIRRORED_WIDTH.with(Cell::get) } else { None }
}

fn draws_mirrored() -> bool {
    mirrored_width().is_some()
}

/// The other side for a text.
pub(crate) fn opposite_side(side: TextHorizontalAlignment) -> TextHorizontalAlignment {
    match side {
        TextHorizontalAlignment::Start | TextHorizontalAlignment::Left => {
            TextHorizontalAlignment::Right
        }
        TextHorizontalAlignment::End | TextHorizontalAlignment::Right => {
            TextHorizontalAlignment::Left
        }
        TextHorizontalAlignment::Center => TextHorizontalAlignment::Center,
    }
}

/// The side of the text that is being drawn.
pub(crate) fn drawn_text_side(side: TextHorizontalAlignment) -> TextHorizontalAlignment {
    if draws_mirrored() { opposite_side(side) } else { side }
}

/// The side of the image that is being drawn.
pub(crate) fn drawn_image_side(side: ImageHorizontalAlignment) -> ImageHorizontalAlignment {
    match side {
        ImageHorizontalAlignment::Left if draws_mirrored() => ImageHorizontalAlignment::Right,
        ImageHorizontalAlignment::Right if draws_mirrored() => ImageHorizontalAlignment::Left,
        side => side,
    }
}

/// The corners of the item that is being drawn.
pub(crate) fn drawn_corners(radius: LogicalBorderRadius) -> LogicalBorderRadius {
    if !draws_mirrored() {
        return radius;
    }
    LogicalBorderRadius::new(
        radius.top_right,
        radius.top_left,
        radius.bottom_left,
        radius.bottom_right,
    )
}

/// The brush of the item that is being drawn. A gradient that fades toward the trailing edge does
/// so in both directions.
pub(crate) fn drawn_brush(brush: Brush) -> Brush {
    let Some(width) = mirrored_width() else { return brush };
    match brush {
        Brush::LinearGradient(gradient) => Brush::LinearGradient(LinearGradientBrush::new(
            (360. - gradient.angle()) % 360.,
            gradient.stops().copied(),
        )),
        Brush::RadialGradient(gradient) => {
            Brush::RadialGradient(match gradient.explicit_center() {
                Some((x, y)) => gradient.with_center(width as f32 - x, y),
                None => gradient,
            })
        }
        brush => brush,
    }
}
