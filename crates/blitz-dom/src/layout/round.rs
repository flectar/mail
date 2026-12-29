//! Snap unrounded CSS-pixel layouts to device pixels.

use taffy::{Layout, Point, Size};
#[cfg(not(feature = "writing-mode"))]
use taffy::{RoundTree as _, TraversePartialTree as _};

#[cfg(not(feature = "writing-mode"))]
use super::LayoutPassState;
use crate::{NodeId, document::BaseDocument};

/// How far a computed border width can be from the whole device pixels it
/// stands for: it is kept in 1/60ths of a CSS pixel.
const BORDER_ERROR: f32 = 1.0 / 50.0;

/// Round a CSS-pixel position to a whole device pixel. A position halfway
/// between two at a fractional scale carries an error in its last digits, and
/// boxes that meet there have to round the same way.
fn device(v: f32, scale: f32) -> f32 {
    let v = v * scale;
    if scale.fract() == 0.0 {
        v.round()
    } else {
        ((v * 256.0).round() / 256.0).round()
    }
}

/// The width of a border in device pixels. One that shows takes at least one.
/// It was computed for the scale the page was last styled at, which can be
/// another than `scale`.
pub(crate) fn device_width(width: f32, scale: f32) -> f32 {
    match width > 0.0 {
        true => device(width, scale).max(1.0),
        false => 0.0,
    }
}

/// The inner edge of a border: where it is in the document, in CSS and in
/// device pixels, and how near another edge has to be to be the same one.
#[derive(Clone, Copy, Default)]
struct InnerEdge {
    pos: f32,
    device_pos: f32,
    reach: f32,
}

impl InnerEdge {
    fn holds(&self, pos: f32) -> bool {
        (pos - self.pos).abs() < self.reach
    }

    /// `outer` moved in by a border, `width` CSS or `device_width` device
    /// pixels wide. A width that is whole in both has no error of its own, and
    /// what touches the border rounds to its inner edge by itself.
    fn inside(outer: Self, width: f32, device_width: f32, scale: f32) -> Self {
        Self {
            pos: outer.pos + width,
            device_pos: outer.device_pos + device_width,
            reach: match width.fract() == 0.0 && device_width == width * scale {
                true => outer.reach,
                false => BORDER_ERROR,
            },
        }
    }
}

/// A box after rounding, which its children are rounded in.
#[derive(Clone, Copy, Default)]
pub(crate) struct RoundedBox {
    pub pos: Point<f32>,
    pub rounded_device_pos: Point<f32>,
    /// The start and end of the padding box on each axis.
    x: [InnerEdge; 2],
    y: [InnerEdge; 2],
}

impl RoundedBox {
    /// Round an edge of a child. One that touches the inside of a border is
    /// put there, or an error in the last digits could round it the other way
    /// and the child would cover the border.
    fn snap(edges: &[InnerEdge; 2], pos: f32, scale: f32) -> InnerEdge {
        match edges.iter().find(|edge| edge.holds(pos)) {
            Some(edge) => InnerEdge { pos, ..*edge },
            None => InnerEdge {
                pos,
                device_pos: device(pos, scale),
                reach: 0.0,
            },
        }
    }
}

/// Round a single node's physical `unrounded` CSS-pixel layout to whole device pixels at `scale`.
///
/// Outer box edges are snapped in cumulative device-pixel coordinates so adjacent boxes meet
/// cleanly without gaps or overlaps. Border widths are snapped independently (css-values-4, "snap
/// a length as a border width") so a non-zero border never rounds to 0 on one side due to the
/// box's fractional position.
pub(crate) fn round_node_layout(
    unrounded: Layout,
    parent: &RoundedBox,
    scale: f32,
) -> (Layout, RoundedBox) {
    let pos = Point {
        x: parent.pos.x + unrounded.location.x,
        y: parent.pos.y + unrounded.location.y,
    };
    let end = Point {
        x: pos.x + unrounded.size.width,
        y: pos.y + unrounded.size.height,
    };
    let left = RoundedBox::snap(&parent.x, pos.x, scale);
    let right = RoundedBox::snap(&parent.x, end.x, scale);
    let top = RoundedBox::snap(&parent.y, pos.y, scale);
    let bottom = RoundedBox::snap(&parent.y, end.y, scale);

    let device = |v: f32| device(v, scale);
    let border = unrounded.border.map(|v| device_width(v, scale));

    let mut layout = unrounded;
    layout.location = Point {
        x: (left.device_pos - parent.rounded_device_pos.x) / scale,
        y: (top.device_pos - parent.rounded_device_pos.y) / scale,
    };
    layout.size = Size {
        width: (right.device_pos - left.device_pos) / scale,
        height: (bottom.device_pos - top.device_pos) / scale,
    };
    layout.scrollbar_size = unrounded.scrollbar_size.map(|v| device(v) / scale);
    layout.border = border.map(|v| v / scale);
    layout.padding = taffy::Rect {
        left: device(pos.x + unrounded.padding.left) - device(pos.x),
        right: device(end.x) - device(end.x - unrounded.padding.right),
        top: device(pos.y + unrounded.padding.top) - device(pos.y),
        bottom: device(end.y) - device(end.y - unrounded.padding.bottom),
    }
    .map(|v| v / scale);
    let overflow = unrounded.scrollable_overflow_rect;
    layout.scrollable_overflow_rect = taffy::Rect {
        left: device(pos.x + overflow.left) - left.device_pos,
        right: device(pos.x + overflow.right) - left.device_pos,
        top: device(pos.y + overflow.top) - top.device_pos,
        bottom: device(pos.y + overflow.bottom) - top.device_pos,
    }
    .map(|v| v / scale);

    let rounded = RoundedBox {
        pos,
        rounded_device_pos: Point {
            x: left.device_pos,
            y: top.device_pos,
        },
        x: [
            InnerEdge::inside(left, unrounded.border.left, border.left, scale),
            InnerEdge::inside(right, -unrounded.border.right, -border.right, scale),
        ],
        y: [
            InnerEdge::inside(top, unrounded.border.top, border.top, scale),
            InnerEdge::inside(bottom, -unrounded.border.bottom, -border.bottom, scale),
        ],
    };
    (layout, rounded)
}

#[cfg(not(feature = "writing-mode"))]
impl LayoutPassState<'_> {
    /// Round every node's `unrounded_layout` to whole device pixels into `final_layout`.
    pub(crate) fn round_layout(&mut self, root: taffy::NodeId) {
        let scale = self.viewport.scale();
        self.round_layout_inner(root, &RoundedBox::default(), scale);
    }

    fn round_layout_inner(&mut self, node_id: taffy::NodeId, parent: &RoundedBox, scale: f32) {
        let unrounded = self.get_unrounded_layout(node_id);
        let (layout, rounded) = round_node_layout(unrounded, parent, scale);
        self.set_final_layout(node_id, &layout);

        for index in 0..self.child_count(node_id) {
            let child = self.get_child_id(node_id, index);
            if !self.is_out_of_flow(child) {
                self.round_layout_inner(child, &rounded, scale);
            }
        }
        for index in 0..self.hoisted_child_count(node_id) {
            let child = self.get_hoisted_child_id(node_id, index);
            self.round_layout_inner(child, &rounded, scale);
        }
    }
}

impl BaseDocument {
    /// Rounds edges inside a node's box as those of its children are rounded.
    /// Takes the horizontal and vertical offset of an edge in unrounded CSS
    /// pixels and gives it in device pixels, both from the node's own corner.
    /// With the `writing-mode` feature the layouts here are those of the box's
    /// placer, so it holds for horizontal text only.
    pub fn device_edges(&self, node_id: NodeId) -> impl Fn(Point<f32>) -> Point<f32> + use<> {
        let scale = self.viewport.scale();
        let mut chain: Vec<_> =
            std::iter::successors(Some(node_id), |&id| self.nodes[id].containing_block()).collect();
        let mut rounded = RoundedBox::default();
        while let Some(id) = chain.pop() {
            (_, rounded) = round_node_layout(*self.nodes[id].unrounded_layout(), &rounded, scale);
        }
        move |offset| Point {
            x: RoundedBox::snap(&rounded.x, rounded.pos.x + offset.x, scale).device_pos
                - rounded.rounded_device_pos.x,
            y: RoundedBox::snap(&rounded.y, rounded.pos.y + offset.y, scale).device_pos
                - rounded.rounded_device_pos.y,
        }
    }
}
