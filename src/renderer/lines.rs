//! The lines of a plain text that share a `div` ([`crate::plain_text_view`]).
//! Each is a paragraph, as if it had a `div` of its own.

use blitz_dom::{BaseDocument, LocalName, Node, NodeId, node::TextLayout};
use parley::layout::{Affinity, Cursor};
use std::ops::Range;

/// Marks a `div` that holds several lines, with a line end between them. The
/// sanitizer keeps no `data-` attribute of a sender's, so a message can't carry
/// one.
pub(crate) const LINES_ATTRIBUTE: &str = "data-lines";

/// Whether each line of the text in `node` is a paragraph.
pub(super) fn are_paragraphs(node: &Node) -> bool {
    node.data.attr(LocalName::from(LINES_ATTRIBUTE)).is_some()
}

/// Whether the text node `node` stands in such lines, right in them or in a
/// link.
pub(super) fn hold(document: &BaseDocument, node: &Node) -> bool {
    let above = |node: &Node| node.parent.and_then(|id| document.get_node(id));
    above(node).is_some_and(|parent| {
        are_paragraphs(parent)
            || parent
                .element_data()
                .is_some_and(|element| element.name.local.as_str() == "a")
                && above(parent).is_some_and(are_paragraphs)
    })
}

/// The paragraphs in the text of `id`: its lines, without the line ends, or
/// all of it.
pub(super) fn paragraphs(
    document: &BaseDocument,
    id: NodeId,
    inline: &TextLayout,
) -> Vec<Range<usize>> {
    if !document.get_node(id).is_some_and(are_paragraphs) {
        return std::iter::once(0..inline.text.len()).collect();
    }
    let mut from = 0;
    inline
        .text
        .split('\n')
        .map(|line| {
            let range = from..from + line.len();
            from = range.end + 1;
            range
        })
        .collect()
}

/// The paragraph at `at`.
pub(super) fn paragraph_at(
    document: &BaseDocument,
    id: NodeId,
    inline: &TextLayout,
    at: usize,
) -> Range<usize> {
    let text = &inline.text;
    if !document.get_node(id).is_some_and(are_paragraphs) {
        return 0..text.len();
    }
    let at = text.floor_char_boundary(at.min(text.len()));
    let from = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let to = text[at..].find('\n').map_or(text.len(), |end| at + end);
    from..to
}

/// What of `selected` is in each paragraph. An empty one is its line end, as
/// it is in a `div` of its own.
pub(super) fn selected(
    document: &BaseDocument,
    id: NodeId,
    inline: &TextLayout,
    selected: Range<usize>,
) -> Vec<Range<usize>> {
    paragraphs(document, id, inline)
        .into_iter()
        .map(|line| {
            let to = if line.is_empty() {
                (line.end + 1).min(inline.text.len())
            } else {
                line.end
            };
            line.start.max(selected.start)..to.min(selected.end)
        })
        .filter(|range| !range.is_empty())
        .collect()
}

/// Where the cursor goes that a key moves from `from` to `to`. It stops at the
/// edge of its paragraph first, and then goes on at the near edge of the next.
pub(super) fn stop(
    document: &BaseDocument,
    id: NodeId,
    inline: &TextLayout,
    from: Cursor,
    to: Cursor,
) -> Cursor {
    let line = paragraph_at(document, id, inline, from.index());
    let at = if to.index() > line.end {
        if from.index() < line.end {
            line.end
        } else {
            line.end + 1
        }
    } else if to.index() < line.start {
        if from.index() > line.start {
            line.start
        } else {
            line.start - 1
        }
    } else {
        return to;
    };
    Cursor::from_byte_index(&inline.layout, at, Affinity::Downstream)
}
