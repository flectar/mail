//! A place in a message, to find it again once the message is laid out in other room: what a
//! composer's view has at its top as the zoom changes below it (#1932).

use super::{GpuEmailRenderer, layout_nodes, semantics::visible};
use blitz_dom::{BaseDocument, Node, NodeId};

/// How far down a line of text or a box, such as a picture, a place is.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    node: NodeId,
    /// The first letter of the line, in bytes of the node's text.
    letter: Option<usize>,
    share: f32,
    /// How far it's from the line or box, when it's in neither.
    gap: f32,
}

/// A line of text or a box without any others in it, from its top to its bottom.
struct Span {
    letter: Option<usize>,
    top: f32,
    bottom: f32,
}

fn spans(node: &Node) -> Vec<Span> {
    if node.try_stylo_element_data().is_none() || !visible(node) {
        return Vec::new();
    }
    let layout = node.final_layout();
    let top = node.absolute_position(0.0, 0.0).y;
    let inline = node
        .element_data()
        .and_then(|element| element.inline_layout_data.as_deref());
    if let Some(inline) = inline {
        let top = top + layout.border.top + layout.padding.top + inline.block_offset;
        let scale = inline.layout.scale();
        let lines = inline.layout.lines().map(|line| Span {
            letter: Some(line.text_range().start),
            top: top + line.metrics().block_min_coord / scale,
            bottom: top + line.metrics().block_max_coord / scale,
        });
        return lines.collect();
    }
    let holds_others = node
        .layout_children
        .borrow()
        .as_ref()
        .is_some_and(|children| !children.is_empty());
    if holds_others || layout.size.height <= 0.0 {
        return Vec::new();
    }
    vec![Span {
        letter: None,
        top,
        bottom: top + layout.size.height,
    }]
}

fn place_at(document: &BaseDocument, y: f32) -> Option<Place> {
    let mut nearest: Option<Place> = None;
    for id in layout_nodes(document) {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        for span in spans(node) {
            let inside = y.clamp(span.top, span.bottom.max(span.top));
            let gap = y - inside;
            if nearest.is_none_or(|nearest| gap.abs() < nearest.gap.abs()) {
                nearest = Some(Place {
                    node: id,
                    letter: span.letter,
                    share: (inside - span.top) / (span.bottom - span.top).max(1.0),
                    gap,
                });
            }
        }
    }
    nearest
}

fn top_of(document: &BaseDocument, place: Place) -> Option<f32> {
    let span = spans(document.get_node(place.node)?)
        .into_iter()
        .take_while(|span| span.letter <= place.letter)
        .last()?;
    Some(span.top + place.share * (span.bottom - span.top) + place.gap)
}

impl GpuEmailRenderer {
    /// What `render_scaled_to_width` painted `y` below the top of the message, for `width`.
    pub(crate) fn place_at(&self, y: f32, width: f32) -> Option<Place> {
        let y = y / self.shown_scale(width);
        place_at(&self.email.as_ref()?.document, y)
    }

    /// How far below the top of the message `place` is, as it's painted now.
    pub(crate) fn top_of(&self, place: Place, width: f32) -> Option<f32> {
        let y = top_of(&self.email.as_ref()?.document, place)?;
        Some(y * self.shown_scale(width))
    }

    /// How large `render_scaled_to_width` shows a pixel of the message.
    fn shown_scale(&self, width: f32) -> f32 {
        self.zoom * width / self.layout_width.max(width)
    }
}
