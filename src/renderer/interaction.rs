use super::details::{self, FindMatch, Searchable};
use super::*;
use parley::layout::{Affinity, Cursor, Selection};
use unicode_segmentation::UnicodeSegmentation;

/// Logical-pixel movement ignored after a long press before word-by-word
/// selection extension begins (matches Android's 8dp touch slop).
const LONG_PRESS_TOUCH_SLOP: f32 = 8.0;

impl GpuEmailRenderer {
    pub(super) fn pointer_input(
        &mut self,
        x: f32,
        y: f32,
        kind: &str,
        mods: InputModifiers,
    ) -> bool {
        if kind == "move" && !self.pointer_down {
            return false;
        }
        let link = matches!(kind, "down" | "up")
            .then(|| self.link_at(x * self.zoom, y * self.zoom))
            .flatten();
        let Some(email) = self.email.as_mut() else {
            return false;
        };
        let before = email.document.get_text_selection_ranges();
        let mut toggled = None;
        match kind {
            "down" | "long-press" => {
                self.pointer_down = true;
                self.press_link = link.map(|url| (x, y, url));
                self.press_section = (kind == "down")
                    .then(|| details::clicked_section(&email.document, x, y))
                    .flatten()
                    .map(|section| (x, y, section));
                let now = Instant::now();
                self.click_count = if self.last_pointer_down.is_some_and(|(time, px, py)| {
                    now.duration_since(time) < Duration::from_millis(500)
                        && (px - x).abs() < 4.0
                        && (py - y).abs() < 4.0
                }) {
                    self.click_count % 3 + 1
                } else {
                    1
                };
                self.last_pointer_down = Some((now, x, y));
                if kind == "long-press" {
                    self.click_count = 2;
                }
                self.selection_unit = None;
                self.handle_drags_anchor = None;
                self.long_press_origin = (kind == "long-press").then_some((x, y));
                if let Some((id, offset)) = email.document.find_text_position(x, y) {
                    if !mods.shift || self.selection_anchor.is_none() {
                        self.selection_anchor = Some((id, offset));
                    }
                    self.selection_focus = Some((id, offset));
                    if self.click_count >= 2 {
                        self.press_link = None;
                        if let Some(range) =
                            unit_at(&email.document, id, offset, self.click_count == 3)
                        {
                            self.selection_anchor = Some((id, range.start));
                            self.selection_focus = Some((id, range.end));
                            self.selection_unit = Some((id, range.start, range.end));
                        }
                    }
                } else {
                    self.selection_anchor = None;
                    self.selection_focus = None;
                    self.long_press_origin = None;
                    email.document.clear_text_selection();
                }
            }
            "move" if self.pointer_down => {
                if self
                    .press_link
                    .as_ref()
                    .is_some_and(|(px, py, _)| (px - x).abs() > 3.0 || (py - y).abs() > 3.0)
                {
                    self.press_link = None;
                }
                if self
                    .press_section
                    .is_some_and(|(px, py, _)| (px - x).abs() > 3.0 || (py - y).abs() > 3.0)
                {
                    self.press_section = None;
                }
                let slop = LONG_PRESS_TOUCH_SLOP / self.zoom;
                let within_long_press_slop = self
                    .long_press_origin
                    .is_some_and(|(ox, oy)| (x - ox).abs() <= slop && (y - oy).abs() <= slop);
                if !within_long_press_slop {
                    self.long_press_origin = None;
                    if let Some(pos) = email.document.find_text_position(x, y) {
                        if let Some((unit, start, end)) = self.selection_unit {
                            // After a long press or a double click the selection
                            // grows a word (or paragraph) at a time and keeps the
                            // first one, so a finger that shifts a little while it
                            // lifts doesn't cut the word short.
                            let whole = self.click_count == 3;
                            let rank = |id: NodeId, offset: usize| {
                                (
                                    self.unit_order
                                        .iter()
                                        .position(|&n| n == id)
                                        .unwrap_or(usize::MAX),
                                    offset,
                                )
                            };
                            let here = unit_at(&email.document, pos.0, pos.1, whole)
                                .unwrap_or(pos.1..pos.1);
                            if rank(pos.0, pos.1) < rank(unit, start) {
                                self.selection_anchor = Some((unit, end));
                                self.selection_focus = Some((pos.0, here.start));
                            } else if rank(pos.0, pos.1) >= rank(unit, end) {
                                self.selection_anchor = Some((unit, start));
                                self.selection_focus = Some((pos.0, here.end));
                            } else {
                                self.selection_anchor = Some((unit, start));
                                self.selection_focus = Some((unit, end));
                            }
                        } else {
                            self.selection_focus = Some(pos);
                        }
                    }
                }
            }
            "up" => {
                self.pointer_down = false;
                self.selection_unit = None;
                self.long_press_origin = None;
                self.handle_drags_anchor = None;
                if let Some((_, _, url)) = self.press_link.take()
                    && link.as_ref() == Some(&url)
                    && self.click_count == 1
                    && !mods.shift
                {
                    self.activation = Some(url);
                }
                if let Some((_, _, section)) = self.press_section.take()
                    && !mods.shift
                    && details::clicked_section(&email.document, x, y) == Some(section)
                {
                    toggled = Some(section);
                }
            }
            "extend-start" | "extend-end" => {
                self.selection_unit = None;
                self.long_press_origin = None;
                let drags_anchor = *self.handle_drags_anchor.get_or_insert_with(|| {
                    let anchor_first = match (self.selection_anchor, self.selection_focus) {
                        (Some(anchor), Some(focus)) => {
                            position_rank(&self.unit_order, anchor)
                                <= position_rank(&self.unit_order, focus)
                        }
                        _ => true,
                    };
                    if kind == "extend-start" {
                        anchor_first
                    } else {
                        !anchor_first
                    }
                });
                if let Some(pos) = email.document.find_text_position(x, y) {
                    if drags_anchor {
                        self.selection_anchor = Some(pos);
                    } else {
                        self.selection_focus = Some(pos);
                    }
                }
            }
            "cancel" => {
                self.pointer_down = false;
                self.press_link = None;
                self.press_section = None;
                self.selection_unit = None;
                self.long_press_origin = None;
                self.handle_drags_anchor = None;
            }
            _ => {}
        }
        if let (Some((a, ai)), Some((f, fi))) = (self.selection_anchor, self.selection_focus) {
            email.document.set_text_selection(a, ai, f, fi);
        }
        let changed = before != email.document.get_text_selection_ranges();
        if !self.overlay_selection {
            self.paint_dirty |= changed;
        }
        if let Some(section) = toggled {
            self.toggle_section_node(section);
            return true;
        }
        changed
    }
    /// Open or close the message's `index`th section, as reader mode's button
    /// for its summary does.
    pub fn toggle_section(&mut self, index: usize) -> bool {
        let Some(email) = self.email.as_mut() else {
            return false;
        };
        let Some(&section) = details::sections(&email.document).get(index) else {
            return false;
        };
        self.toggle_section_node(section);
        true
    }
    fn toggle_section_node(&mut self, section: NodeId) {
        let Some(email) = self.email.as_mut() else {
            return;
        };
        // The selection could lie in what closes, and a click selects nothing.
        email.document.clear_text_selection();
        self.selection_anchor = None;
        self.selection_focus = None;
        self.selection_unit = None;
        self.long_press_origin = None;
        self.handle_drags_anchor = None;
        details::toggle(&mut email.document, section);
        self.relayout_now();
    }
    pub fn take_activation(&mut self) -> Option<String> {
        self.activation.take()
    }
    pub fn selection_active(&self) -> bool {
        self.pointer_down || self.handle_drags_anchor.is_some()
    }
    /// The scroll follows the zoom, so the view keeps its top. It stays as
    /// large, and so shows less of a message zoomed in.
    pub fn set_zoom(&mut self, zoom: f32) {
        let zoom = zoom.clamp(0.5, 3.0);
        self.visible_height *= self.zoom / zoom;
        self.zoom = zoom;
        self.last_size = None;
        self.dirty = true;
        #[cfg(any(feature = "gpu-renderer", test))]
        {
            self.gpu_refused = None;
        }
    }
    pub fn clear_selection(&mut self) {
        if let Some(email) = self.email.as_mut() {
            email.document.clear_text_selection();
        }
        self.selection_anchor = None;
        self.selection_focus = None;
        self.selection_unit = None;
        self.long_press_origin = None;
        self.handle_drags_anchor = None;
        self.paint_dirty = true;
    }
    pub(super) fn move_selection(&mut self, key: Key, mods: InputModifiers) {
        let Key::Named(key) = key else {
            return;
        };
        let Some(email) = self.email.as_mut() else {
            return;
        };
        // In layout order, which includes the anonymous blocks that hold text
        // next to a block.
        let roots: Vec<NodeId> = details::inline_roots(&email.document)
            .into_iter()
            .filter(|&id| {
                email
                    .document
                    .get_node(id)
                    .and_then(|node| node.element_data())
                    .and_then(|e| e.inline_layout_data.as_ref())
                    .is_some_and(|l| !l.text.is_empty())
            })
            .collect();
        let Some(first) = roots.first().copied() else {
            return;
        };
        let (id, offset) = self.selection_focus.unwrap_or((first, 0));
        let Some(inline) = email
            .document
            .get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|e| e.inline_layout_data.as_ref())
        else {
            return;
        };
        let selection = Selection::from_byte_index(&inline.layout, offset, Affinity::Downstream);
        let word = mods.control || mods.alt || mods.meta;
        let next = match key {
            NamedKey::ArrowLeft if word => selection.previous_visual_word(&inline.layout, false),
            NamedKey::ArrowRight if word => selection.next_visual_word(&inline.layout, false),
            NamedKey::ArrowLeft => selection.previous_visual(&inline.layout, false),
            NamedKey::ArrowRight => selection.next_visual(&inline.layout, false),
            NamedKey::ArrowUp => selection.previous_line(&inline.layout, false),
            NamedKey::ArrowDown => selection.next_line(&inline.layout, false),
            NamedKey::Home => selection.line_start(&inline.layout, false),
            NamedKey::End => selection.line_end(&inline.layout, false),
            NamedKey::PageUp => selection.move_lines(&inline.layout, -20, false),
            NamedKey::PageDown => selection.move_lines(&inline.layout, 20, false),
            _ => return,
        };
        let mut focus = (id, next.focus().index());
        let backwards = matches!(
            key,
            NamedKey::ArrowLeft | NamedKey::ArrowUp | NamedKey::PageUp | NamedKey::Home
        );
        if word && matches!(key, NamedKey::Home | NamedKey::End) {
            let target = if backwards {
                first
            } else {
                *roots.last().unwrap()
            };
            focus = (
                target,
                if backwards {
                    0
                } else {
                    email
                        .document
                        .get_node(target)
                        .unwrap()
                        .element_data()
                        .unwrap()
                        .inline_layout_data
                        .as_ref()
                        .unwrap()
                        .text
                        .len()
                },
            );
        } else if focus.1 == offset {
            let index = roots.iter().position(|n| *n == id).unwrap_or(0);
            let target = if backwards {
                index.checked_sub(1)
            } else {
                (index + 1 < roots.len()).then_some(index + 1)
            };
            if let Some(target) = target {
                let id = roots[target];
                let len = email
                    .document
                    .get_node(id)
                    .unwrap()
                    .element_data()
                    .unwrap()
                    .inline_layout_data
                    .as_ref()
                    .unwrap()
                    .text
                    .len();
                focus = (id, if backwards { len } else { 0 });
            }
        }
        if !mods.shift || self.selection_anchor.is_none() {
            self.selection_anchor = Some(if mods.shift { (id, offset) } else { focus });
        }
        self.selection_focus = Some(focus);
        let (a, ai) = self.selection_anchor.unwrap();
        email.document.set_text_selection(a, ai, focus.0, focus.1);
        self.paint_dirty = true;
    }
    pub fn find(&mut self, query: &str, direction: i32) -> (usize, usize, Option<f32>) {
        if self.email.is_none() {
            return (0, 0, None);
        }
        if query != self.find_query {
            self.find_query = query.into();
            self.find_index = 0;
            self.collect_find_matches();
        } else {
            if self.find_revision != self.metadata_revision {
                self.collect_find_matches();
            }
            if !self.find_matches.is_empty() {
                self.find_index = (self.find_index as i32 + direction)
                    .rem_euclid(self.find_matches.len() as i32)
                    as usize;
            }
        }
        // A match in a closed section opens it, and then any closed section
        // that the match is still in (HTML, "Interaction with details").
        for _ in 0..16 {
            let Some(&FindMatch::Hidden(section)) = self.find_matches.get(self.find_index) else {
                break;
            };
            let Some(email) = self.email.as_mut() else {
                break;
            };
            details::open_section(&mut email.document, section);
            if !self.relayout_now() {
                break;
            }
            self.collect_find_matches();
        }
        let Some(email) = self.email.as_mut() else {
            return (0, 0, None);
        };
        if query.is_empty() {
            email.document.clear_text_selection();
            self.selection_anchor = None;
            self.selection_focus = None;
            self.paint_dirty = true;
        }
        // Every match is highlighted, as browsers do, and the current one
        // most strongly. It's also selected, so it stays selected when find
        // ends.
        let highlights: Vec<_> = self
            .find_matches
            .iter()
            .enumerate()
            .filter_map(|(index, found)| match *found {
                FindMatch::Shown(id, start, end) => Some(blitz_dom::TextHighlight {
                    node: id,
                    range: start..end,
                    active: index == self.find_index,
                }),
                FindMatch::Hidden(_) => None,
            })
            .collect();
        if email.document.text_highlights() != highlights.as_slice() {
            email.document.set_text_highlights(highlights);
            self.paint_dirty = true;
        }
        let count = self.find_matches.len();
        let y = if let Some(&FindMatch::Shown(id, start, end)) =
            self.find_matches.get(self.find_index)
        {
            email.document.set_text_selection(id, start, id, end);
            self.selection_anchor = Some((id, start));
            self.selection_focus = Some((id, end));
            self.paint_dirty = true;
            email.document.get_node(id).and_then(|n| {
                let inline = n.element_data()?.inline_layout_data.as_ref()?;
                let cursor = Cursor::from_byte_index(&inline.layout, start, Affinity::Downstream);
                Some(
                    (n.absolute_position(0.0, 0.0).y
                        + cursor.geometry(&inline.layout, 1.0).y0 as f32 / inline.layout.scale())
                        * self.zoom,
                )
            })
        } else {
            None
        };
        (if count == 0 { 0 } else { self.find_index + 1 }, count, y)
    }

    /// Ends find: the matches are no longer highlighted, and the current one
    /// stays selected, as in browsers.
    pub fn end_find(&mut self) {
        if let Some(email) = self.email.as_mut()
            && !email.document.text_highlights().is_empty()
        {
            email.document.set_text_highlights(Vec::new());
            self.paint_dirty = true;
        }
    }

    /// Find the current query in the message as it is laid out now, keeping
    /// the current match's place in the list.
    fn collect_find_matches(&mut self) {
        self.find_revision = self.metadata_revision;
        self.find_matches.clear();
        let Some(email) = self.email.as_ref() else {
            return;
        };
        let query = self.find_query.to_lowercase();
        if query.is_empty() {
            return;
        }
        for run in details::searchable(&email.document) {
            if self.find_matches.len() >= 2000 {
                break;
            }
            match run {
                Searchable::Shown(id) => {
                    let Some(inline) = email
                        .document
                        .get_node(id)
                        .and_then(|node| node.element_data())
                        .and_then(|element| element.inline_layout_data.as_ref())
                    else {
                        continue;
                    };
                    // Map folded characters back to original UTF-8 offsets.
                    // Inline elements' edges, laid out as invisible characters,
                    // are skipped, so text on both sides of one still matches.
                    let mut folded = String::new();
                    let mut offsets = Vec::new();
                    for (i, c) in inline.text.char_indices() {
                        if blitz_dom::node::is_inline_edge_char(c) {
                            continue;
                        }
                        for lower in c.to_lowercase() {
                            for _ in 0..lower.len_utf8() {
                                offsets.push(i);
                            }
                            folded.push(lower);
                        }
                    }
                    offsets.push(inline.text.len());
                    for (i, m) in folded.match_indices(&query) {
                        let start = offsets[i];
                        let last = offsets[i + m.len() - 1];
                        let end = last + inline.text[last..].chars().next().unwrap().len_utf8();
                        self.find_matches.push(FindMatch::Shown(id, start, end));
                        if self.find_matches.len() >= 2000 {
                            break;
                        }
                    }
                }
                Searchable::Hidden { details, blocks } => {
                    for block in blocks {
                        let found = block.to_lowercase().matches(&query).count();
                        self.find_matches
                            .extend(std::iter::repeat_n(FindMatch::Hidden(details), found));
                    }
                    self.find_matches.truncate(2000);
                }
            }
        }
        self.find_index = self
            .find_index
            .min(self.find_matches.len().saturating_sub(1));
    }
}

impl GpuEmailRenderer {
    fn caret_at(&self, pos: Option<(NodeId, usize)>) -> crate::ReaderCaret {
        let Some((id, offset)) = pos else {
            return Default::default();
        };
        let Some(node) = self.email.as_ref().and_then(|e| e.document.get_node(id)) else {
            return Default::default();
        };
        let Some(inline) = node
            .element_data()
            .and_then(|e| e.inline_layout_data.as_ref())
        else {
            return Default::default();
        };
        let rect = Cursor::from_byte_index(&inline.layout, offset, Affinity::Downstream)
            .geometry(&inline.layout, 1.0);
        let origin = node.absolute_position(0.0, 0.0);
        let layout = node.final_layout();
        crate::ReaderCaret {
            x: (origin.x
                + layout.border.left
                + layout.padding.left
                + rect.x0 as f32 / inline.layout.scale())
                * self.zoom,
            y: (origin.y
                + layout.border.top
                + layout.padding.top
                + rect.y0 as f32 / inline.layout.scale())
                * self.zoom,
            height: (rect.y1 - rect.y0) as f32 / inline.layout.scale() * self.zoom,
            valid: true,
        }
    }
    pub fn focus_caret(&self) -> crate::ReaderCaret {
        self.caret_at(self.selection_focus)
    }
    pub fn selection_carets(&self) -> (crate::ReaderCaret, crate::ReaderCaret) {
        let (start, end) = match (self.selection_anchor, self.selection_focus) {
            (Some(anchor), Some(focus)) => {
                let (s, e) = ordered_positions(&self.unit_order, anchor, focus);
                (Some(s), Some(e))
            }
            other => other,
        };
        (self.caret_at(start), self.caret_at(end))
    }
    /// Highlight rectangles for the current text selection in logical reader
    /// coordinates (scaled by `self.zoom`), filtered to the visible viewport
    /// plus a small buffer so active drags on the CPU renderer can show live
    /// feedback without re-rasterizing full tiles on every pointer move.
    pub fn selection_rects(&self) -> Vec<crate::ReaderRect> {
        let Some(email) = self.email.as_ref() else {
            return Vec::new();
        };
        let ranges = email.document.get_text_selection_ranges();
        if ranges.is_empty() {
            return Vec::new();
        }
        let view_top = (self.visible_scroll_y - 200.0).max(0.0);
        let view_bottom = self.visible_scroll_y + self.visible_height.max(1200.0) + 200.0;
        let mut rects = Vec::new();
        for (id, start, end) in ranges {
            if start >= end {
                continue;
            }
            let Some(node) = email.document.get_node(id) else {
                continue;
            };
            let Some(inline) = node
                .element_data()
                .and_then(|e| e.inline_layout_data.as_ref())
            else {
                continue;
            };
            let origin = node.absolute_position(0.0, 0.0);
            let layout = node.final_layout();
            if origin.y + layout.size.height < view_top || origin.y > view_bottom {
                continue;
            }
            let base_x = origin.x + layout.border.left + layout.padding.left;
            let base_y = origin.y + layout.border.top + layout.padding.top;
            let scale = inline.layout.scale().max(f32::EPSILON);
            let selection = Selection::new(
                Cursor::from_byte_index(&inline.layout, start, Affinity::Downstream),
                Cursor::from_byte_index(&inline.layout, end, Affinity::Downstream),
            );
            for (bbox, _) in selection.geometry(&inline.layout) {
                let y = base_y + bbox.y0 as f32 / scale;
                let h = (bbox.y1 - bbox.y0) as f32 / scale;
                let w = (bbox.x1 - bbox.x0) as f32 / scale;
                if w <= 0.0 || h <= 0.0 {
                    continue;
                }
                if y + h < view_top || y > view_bottom {
                    continue;
                }
                rects.push(crate::ReaderRect {
                    x: (base_x + bbox.x0 as f32 / scale) * self.zoom,
                    y: y * self.zoom,
                    width: w * self.zoom,
                    height: h * self.zoom,
                });
            }
        }
        rects
    }
    pub fn selection_bookmark(&self) -> Option<(usize, usize)> {
        let email = self.email.as_ref()?;
        let (anchor, focus) = (self.selection_anchor?, self.selection_focus?);
        let (mut start, mut end, mut offset) = (None, None, 0);
        for (id, len) in text_runs(&email.document) {
            if id == anchor.0 {
                start = Some(offset + anchor.1);
            }
            if id == focus.0 {
                end = Some(offset + focus.1);
            }
            offset += len;
        }
        Some((start?, end?))
    }
    pub fn restore_selection(&mut self, bookmark: Option<(usize, usize)>) {
        let Some((start, end)) = bookmark else {
            return;
        };
        let Some(email) = self.email.as_mut() else {
            return;
        };
        let mut offset = 0;
        let (mut anchor, mut focus) = (None, None);
        for (id, len) in text_runs(&email.document) {
            let boundary = |at: usize| {
                email
                    .document
                    .get_node(id)
                    .and_then(|node| node.element_data())
                    .and_then(|e| e.inline_layout_data.as_ref())
                    .map_or(at, |inline| inline.text.floor_char_boundary(at))
            };
            if start >= offset && start <= offset + len && anchor.is_none() {
                anchor = Some((id, boundary(start - offset)));
            }
            if end >= offset && end <= offset + len && focus.is_none() {
                focus = Some((id, boundary(end - offset)));
            }
            offset += len;
        }
        if let (Some((a, ai)), Some((f, fi))) = (anchor, focus) {
            email.document.set_text_selection(a, ai, f, fi);
            self.selection_anchor = anchor;
            self.selection_focus = focus;
            self.paint_dirty = true;
        }
    }
}

/// The laid out runs of text in layout order with their lengths, which a
/// selection bookmark counts through.
fn text_runs(document: &blitz_dom::BaseDocument) -> Vec<(NodeId, usize)> {
    details::inline_roots(document)
        .into_iter()
        .filter_map(|id| {
            let inline = document
                .get_node(id)?
                .element_data()?
                .inline_layout_data
                .as_ref()?;
            Some((id, inline.text.len()))
        })
        .collect()
}

/// The word at `offset` in a run of text, or the whole run for a paragraph.
fn unit_at(
    document: &blitz_dom::BaseDocument,
    id: NodeId,
    offset: usize,
    paragraph: bool,
) -> Option<std::ops::Range<usize>> {
    let inline = document
        .get_node(id)?
        .element_data()?
        .inline_layout_data
        .as_ref()?;
    if paragraph {
        return Some(0..inline.text.len());
    }
    Some(
        inline
            .text
            .split_word_bound_indices()
            .find(|(i, w)| *i <= offset && offset < i + w.len())
            .map(|(i, w)| i..i + w.len())
            .unwrap_or(offset..offset),
    )
}

fn position_rank(order: &[NodeId], (id, offset): (NodeId, usize)) -> (usize, usize) {
    (
        order.iter().position(|&n| n == id).unwrap_or(usize::MAX),
        offset,
    )
}

/// Order two text positions by their place in `order` (inline-root order, then
/// byte offset) so the start handle always precedes the end handle.
fn ordered_positions(
    order: &[NodeId],
    a: (NodeId, usize),
    b: (NodeId, usize),
) -> ((NodeId, usize), (NodeId, usize)) {
    if position_rank(order, a) <= position_rank(order, b) {
        (a, b)
    } else {
        (b, a)
    }
}
