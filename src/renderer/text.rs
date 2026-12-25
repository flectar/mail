//! Map between logical message text and the visual clusters in a Blitz line.
use blitz_dom::{
    BaseDocument, NodeId,
    node::{GeneratedText, TextLayout},
};
use keyboard_types::NamedKey;
use parley::layout::{Affinity, Cluster, Cursor, PositionedLayoutItem, Selection};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn inline(doc: &BaseDocument, id: NodeId) -> Option<&TextLayout> {
    doc.get_node(id)?
        .element_data()?
        .inline_layout_data
        .as_deref()
}

/// Double clicks and Find already have document offsets. Selecting an
/// entire paragraph can instead put a handle on the invisible controls
/// enclosing an opposite-direction span. Attach it to the text inside.
pub(super) fn handle_cursor(inline: &TextLayout, at: usize, side: Affinity) -> Cursor {
    let layout = &inline.layout;
    let cursor = Cursor::from_byte_index(layout, at, side);
    let mut adjacent = match side {
        Affinity::Downstream => cursor.downstream_cluster(layout),
        Affinity::Upstream => cursor.upstream_cluster(layout),
    };
    while let Some(cluster) = adjacent {
        if cluster.style().brush.generated == GeneratedText::None {
            let range = cluster.text_range();
            let offset = if side == Affinity::Downstream {
                range.start
            } else {
                range.end
            };
            return Cursor::from_byte_index(layout, offset, side);
        }
        adjacent = match side {
            Affinity::Downstream => cluster.next_logical(),
            Affinity::Upstream => cluster.previous_logical(),
        };
    }
    cursor
}

/// Where what stands in the line of the caret at `x` begins and ends, from
/// left to right. The caret begins at `top`.
pub(super) fn line_ends(inline: &TextLayout, top: f32, x: f32) -> (f32, f32) {
    let line = inline.layout.lines().find(|line| {
        let line = line.metrics();
        line.block_min_coord.min(line.content_block_min_coord) >= top
    });
    line.into_iter()
        .flat_map(|line| line.items())
        .map(|item| match item {
            PositionedLayoutItem::GlyphRun(run) => (run.offset(), run.advance()),
            PositionedLayoutItem::InlineBox(picture) => (picture.x, picture.width),
        })
        .fold((x, x), |(left, right), (start, width)| {
            (left.min(start), right.max(start + width))
        })
}

/// A glyph run can contain several styles, and runs appear in visual
/// order. Group contiguous clusters by source node before sorting by byte.
pub(super) fn spans(inline: &TextLayout, selected: Range<usize>) -> Vec<(Range<usize>, NodeId)> {
    let mut spans: Vec<(Range<usize>, NodeId)> = Vec::new();
    for line in inline.layout.lines() {
        let line_range = line.text_range();
        if line_range.end <= selected.start || line_range.start >= selected.end {
            continue;
        }
        for run in line.runs() {
            for cluster in run.clusters() {
                let brush = cluster.style().brush;
                let range = cluster.text_range();
                let range = range.start.max(selected.start)..range.end.min(selected.end);
                if range.is_empty() || brush.generated != GeneratedText::None {
                    continue;
                }
                if let Some((previous, id)) = spans.last_mut()
                    && *id == brush.id
                    && previous.end == range.start
                {
                    previous.end = range.end;
                } else {
                    spans.push((range, brush.id));
                }
            }
        }
    }
    spans.sort_unstable_by_key(|(range, _)| range.start);
    spans
}

/// Keep the side of the cluster the user hit. At a bidi boundary the byte
/// index alone cannot distinguish the two ends of the run.
pub(super) fn cursor_at(
    doc: &BaseDocument,
    x: f32,
    y: f32,
) -> Option<(NodeId, Cursor, &TextLayout)> {
    let hit = doc.hit(x, y)?;
    let id = doc.get_node(hit.node_id)?.inline_root_ancestor()?.id;
    let inline = inline(doc, id)?;
    let layout = &inline.layout;
    // Text hits are already relative to the line boxes. A hit in the
    // surrounding whitespace is relative to the content box.
    let y = if hit.is_text {
        hit.y
    } else {
        hit.y - inline.block_offset
    };
    let (x, y) = (hit.x * layout.scale(), y * layout.scale());
    // A line with nothing but images in it has no place for a cursor. Parley
    // would take the end of the paragraph.
    if !inline.text.is_empty() && Cluster::from_point(layout, x, y).is_none() {
        return None;
    }
    Some((id, Cursor::from_point(layout, x, y), inline))
}

pub(super) fn unit_at(inline: &TextLayout, cursor: Cursor, paragraph: bool) -> Range<usize> {
    if paragraph {
        return 0..inline.text.len();
    }
    // A hit on the trailing half of the last letter still belongs to this
    // word. Split the document text so generated isolates cannot join it.
    let offset = cursor
        .index()
        .saturating_sub(usize::from(cursor.affinity() == Affinity::Upstream));
    let visible = inline.document_text(0..inline.text.len()).unwrap();
    let at = if visible.len() == inline.text.len() {
        offset
    } else {
        inline
            .document_char_indices(0..inline.text.floor_char_boundary(offset))
            .map(|(_, c)| c.len_utf8())
            .sum()
    };
    let Some((i, word)) = visible
        .split_word_bound_indices()
        .find(|(i, w)| at < i + w.len())
    else {
        return cursor.index()..cursor.index();
    };
    if visible.len() == inline.text.len() {
        return i..i + word.len();
    }
    let mut chars = inline
        .document_char_indices(0..inline.text.len())
        .skip(visible[..i].chars().count());
    let (a, first) = chars.next().unwrap();
    let (b, last) = chars
        .take(word.chars().count() - 1)
        .last()
        .unwrap_or((a, first));
    a..b + last.len_utf8()
}

/// Move one visible cluster. Parley's visual iterator goes left to right
/// across lines. An RTL paragraph instead continues at the right of the
/// following line when moving left.
fn horizontal(inline: &TextLayout, cursor: Cursor, left: bool) -> Option<Cursor> {
    let layout = &inline.layout;
    let owner = match cursor.affinity() {
        Affinity::Upstream => cursor.upstream_cluster(layout),
        Affinity::Downstream => cursor.downstream_cluster(layout),
    }?;
    let line = owner.path().line_index();
    let mut adjacent = cursor.visual_clusters(layout)[usize::from(!left)];
    while let Some(cluster) = adjacent.filter(|c| c.path().line_index() == line) {
        if cluster.is_hard_line_break() {
            break;
        }
        if cluster.style().brush.generated == GeneratedText::None {
            let range = cluster.text_range();
            return Some(if left == cluster.is_rtl() {
                Cursor::from_byte_index(layout, range.end, Affinity::Upstream)
            } else {
                Cursor::from_byte_index(layout, range.start, Affinity::Downstream)
            });
        }
        adjacent = if left {
            cluster.previous_visual()
        } else {
            cluster.next_visual()
        };
    }
    let previous = left != layout.is_rtl();
    let next = layout.get(if previous {
        line.checked_sub(1)?
    } else {
        line + 1
    })?;
    let range = next.text_range();
    Some(if !previous {
        Cursor::from_byte_index(layout, range.start, Affinity::Downstream)
    } else if next.break_reason() == parley::BreakReason::Explicit {
        Cursor::from_byte_index(layout, range.end.saturating_sub(1), Affinity::Downstream)
    } else {
        Cursor::from_byte_index(layout, range.end, Affinity::Upstream)
    })
}

pub(super) fn move_cursor(
    doc: &BaseDocument,
    order: &[NodeId],
    (id, offset): (NodeId, usize),
    affinity: Affinity,
    key: NamedKey,
    word: bool,
) -> Option<(NodeId, Cursor)> {
    let edge = |id, end| {
        let text = inline(doc, id)?;
        let at = if end { text.text.len() } else { 0 };
        (!text.text.is_empty()).then(|| {
            (
                id,
                Cursor::from_byte_index(&text.layout, at, Affinity::Downstream),
            )
        })
    };
    if word && matches!(key, NamedKey::Home | NamedKey::End) {
        return if key == NamedKey::Home {
            order.iter().find_map(|&id| edge(id, false))
        } else {
            order.iter().rev().find_map(|&id| edge(id, true))
        };
    }
    let text = inline(doc, id)?;
    let layout = &text.layout;
    let cursor = Cursor::from_byte_index(layout, offset, affinity);
    let selection = Selection::new(cursor, cursor);
    let next = match key {
        NamedKey::ArrowLeft if word => cursor.previous_visual_word(layout),
        NamedKey::ArrowRight if word => cursor.next_visual_word(layout),
        NamedKey::ArrowLeft | NamedKey::ArrowRight => {
            let step = |from| horizontal(text, from, key == NamedKey::ArrowLeft);
            // The end of a wrapped line and the start of the next are one
            // place in the text, which takes no press of its own.
            match step(cursor) {
                Some(next) if next.index() == cursor.index() => step(next),
                next => next,
            }
            .unwrap_or(cursor)
        }
        NamedKey::ArrowUp => selection.previous_line(layout, false).focus(),
        NamedKey::ArrowDown => selection.next_line(layout, false).focus(),
        NamedKey::Home => return Some((id, selection.line_start(layout, false).focus())),
        NamedKey::End => return Some((id, selection.line_end(layout, false).focus())),
        NamedKey::PageUp => selection.move_lines(layout, -20, false).focus(),
        NamedKey::PageDown => selection.move_lines(layout, 20, false).focus(),
        _ => return None,
    };
    if next != cursor {
        return Some((id, next));
    }
    let backwards = match key {
        NamedKey::ArrowLeft => !layout.is_rtl(),
        NamedKey::ArrowRight => layout.is_rtl(),
        _ => matches!(key, NamedKey::ArrowUp | NamedKey::PageUp),
    };
    let i = order.iter().position(|&n| n == id)?;
    let target = if backwards {
        order[..i].iter().rev().find_map(|&id| edge(id, true))
    } else {
        order[i + 1..].iter().find_map(|&id| edge(id, false))
    };
    target.or(Some((id, cursor)))
}

/// Match a lowercased query in reading order. Keep the original UTF-8 byte
/// offsets even across generated placeholders and expanding lowercases.
pub(super) fn matches<'a>(
    inline: &'a TextLayout,
    query: &'a str,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut folded = String::new();
    let mut offsets = Vec::new();
    for (i, c) in inline.document_char_indices(0..inline.text.len()) {
        for lower in c.to_lowercase() {
            offsets.extend(std::iter::repeat_n(i, lower.len_utf8()));
            folded.push(lower);
        }
    }
    let mut from = 0;
    std::iter::from_fn(move || {
        if query.is_empty() {
            return None;
        }
        let i = from + folded[from..].find(query)?;
        from = i + query.len();
        let last = offsets[from - 1];
        Some(offsets[i]..last + inline.text[last..].chars().next()?.len_utf8())
    })
}
