//! What is read stays where it is while pictures above it get their size.
use super::text;
use blitz_dom::{BaseDocument, NodeId, local_name};
use std::cell::Cell;

/// What the top of the view shows, by which the view finds it again after a
/// new layout.
pub(super) struct ReadingPlace {
    anchor: Anchor,
    /// How far below the top of the view it is, in logical pixels.
    below: f32,
}

#[derive(Debug, PartialEq)]
enum Anchor {
    /// The line with this byte of a paragraph's text.
    Line(NodeId, usize),
    Picture(NodeId),
}

impl ReadingPlace {
    /// The first line that starts in the view, which is `height` high from
    /// `top` on, or the picture before that line. A picture in the view that
    /// gets its size then moves the text after it, not the one before. Else
    /// it's the picture that fills the view. None at the start of a message.
    pub(super) fn of(
        document: &BaseDocument,
        paragraphs: &[NodeId],
        (top, height): (f32, f32),
        zoom: f32,
    ) -> Option<Self> {
        if top <= 0.0 {
            return None;
        }
        let end = top + height;
        let line = paragraphs
            .iter()
            .filter_map(|&id| first_line(document, id, top))
            .find(|(_, y)| *y < end);
        let before = line.as_ref().map_or(end, |(_, y)| *y);
        let mut first: Option<(NodeId, f32)> = None;
        let mut across = None;
        document.visit(|id, node| {
            if !node.data.is_element_with_tag_name(&local_name!("img")) {
                return;
            }
            let y = node.absolute_position(0.0, 0.0).y;
            if y >= top && y < first.map_or(before, |(_, first)| first) {
                first = Some((id, y));
            } else if y < top && y + node.final_layout().size.height >= end {
                across = Some((id, y));
            }
        });
        let picture = |(id, y)| (Anchor::Picture(id), y);
        let (anchor, y) = first
            .map(picture)
            .or(line)
            .or_else(|| across.map(picture))?;
        Some(Self {
            anchor,
            below: (y - top) * zoom,
        })
    }

    /// Moves the view, which starts at `top`, to where this is after a layout.
    /// Adds how many logical pixels that is to `moved`.
    pub(super) fn keep(self, document: &BaseDocument, zoom: f32, top: &mut f32, moved: &Cell<f32>) {
        let y = match self.anchor {
            Anchor::Picture(id) => document
                .get_node(id)
                .map(|node| node.absolute_position(0.0, 0.0).y),
            Anchor::Line(id, at) => lines(document, id).and_then(|mut lines| {
                lines.find_map(|(range, y)| range.contains(&at).then_some(y))
            }),
        };
        let Some(y) = y.filter(|y| y.is_finite()) else {
            return;
        };
        let by = ((y - *top) * zoom - self.below).max(-*top * zoom);
        // Less isn't seen, and rounding alone comes to that.
        if by.abs() >= 0.5 {
            *top += by / zoom;
            moved.set(moved.get() + by);
        }
    }
}

/// The lines of a paragraph, with where each starts in the document.
fn lines(
    document: &BaseDocument,
    id: NodeId,
) -> Option<impl Iterator<Item = (std::ops::Range<usize>, f32)>> {
    let inline = text::inline(document, id)?;
    let node = document.get_node(id)?;
    let layout = node.final_layout();
    let origin = node.absolute_position(0.0, 0.0).y
        + layout.border.top
        + layout.padding.top
        + inline.block_offset;
    let scale = inline.layout.scale();
    Some(inline.layout.lines().map(move |line| {
        let y = origin + line.metrics().block_min_coord / scale;
        (line.text_range(), y)
    }))
}

/// The first line of a paragraph that has words and starts at `top` or below.
fn first_line(document: &BaseDocument, id: NodeId, top: f32) -> Option<(Anchor, f32)> {
    let node = document.get_node(id)?;
    let bottom = node.absolute_position(0.0, 0.0).y + node.final_layout().size.height;
    if bottom <= top {
        return None;
    }
    let text = &text::inline(document, id)?.text;
    lines(document, id)?.find_map(|(range, y)| {
        let words = text.get(range.clone())?;
        let word = words.find(|c: char| !c.is_whitespace())?;
        (y >= top).then_some((Anchor::Line(id, range.start + word), y))
    })
}
