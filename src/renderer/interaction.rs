use super::details::{self, FindMatch, Searchable};
use super::*;
use crate::text_search::{self, Sought};
use parley::layout::{Affinity, Cursor};
use style::values::specified::box_::DisplayOutside;

/// Character positions within document paragraphs survive re-layout,
/// including a change to the bidi controls generated around inline spans.
pub(crate) struct SelectionBookmark {
    anchor: (usize, usize),
    focus: (usize, usize),
    affinity: Affinity,
    text: Option<String>,
}

/// Logical-pixel movement ignored after a long press before word-by-word
/// selection extension begins (matches Android's 8dp touch slop).
const LONG_PRESS_TOUCH_SLOP: f32 = 8.0;

impl super::PreparedEmail {
    /// `section` opens or closes. Whether the end that repeats an earlier
    /// message is open is remembered by itself (renderer/quotes.rs).
    fn section_changes(&mut self, section: NodeId) {
        let repeated = self
            .document
            .get_node(section)
            .is_some_and(super::quotes::is_repeated);
        self.sections_changed |= !repeated;
    }
}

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
                if let Some((id, cursor, inline)) = text::cursor_at(&email.document, x, y) {
                    let offset = cursor.index();
                    self.focus_affinity = cursor.affinity();
                    if !mods.shift || self.selection_anchor.is_none() {
                        self.selection_anchor = Some((id, offset));
                    }
                    self.selection_focus = Some((id, offset));
                    if self.click_count >= 2 {
                        self.press_link = None;
                        let range = text::unit_at(inline, cursor, self.click_count == 3);
                        self.selection_anchor = Some((id, range.start));
                        self.selection_focus = Some((id, range.end));
                        self.focus_affinity = Affinity::Upstream;
                        self.selection_unit = Some((id, range.start, range.end));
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
                    if let Some((id, cursor, inline)) = text::cursor_at(&email.document, x, y) {
                        let pos = (id, cursor.index());
                        if let Some((unit, start, end)) = self.selection_unit {
                            // After a long press or a double click the selection
                            // grows a word (or paragraph) at a time and keeps the
                            // first one, so a finger that shifts a little while it
                            // lifts doesn't cut the word short.
                            let here = text::unit_at(inline, cursor, self.click_count == 3);
                            let rank = |pos| position_rank(&self.unit_order, pos);
                            if rank((id, here.start)) < rank((unit, start)) {
                                self.selection_anchor = Some((unit, end));
                                self.selection_focus = Some((id, here.start));
                                self.focus_affinity = Affinity::Downstream;
                            } else {
                                self.selection_anchor = Some((unit, start));
                                self.selection_focus =
                                    Some(if rank((id, here.end)) > rank((unit, end)) {
                                        (id, here.end)
                                    } else {
                                        (unit, end)
                                    });
                                self.focus_affinity = Affinity::Upstream;
                            }
                        } else {
                            self.selection_focus = Some(pos);
                            self.focus_affinity = cursor.affinity();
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
                if let Some((id, cursor, _)) = text::cursor_at(&email.document, x, y) {
                    let pos = (id, cursor.index());
                    if drags_anchor {
                        self.selection_anchor = Some(pos);
                    } else {
                        self.selection_focus = Some(pos);
                        self.focus_affinity = cursor.affinity();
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
    /// Whether the user, find in page or a link followed opened or closed a
    /// section. The message prepared again has them as it was sent.
    pub(crate) fn sections_changed(&self) -> bool {
        self.email
            .as_ref()
            .is_some_and(|email| email.sections_changed)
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
        email.section_changes(section);
        self.relayout_now();
    }
    pub fn take_activation(&mut self) -> Option<String> {
        self.activation.take()
    }
    pub fn selection_active(&self) -> bool {
        self.pointer_down || self.handle_drags_anchor.is_some()
    }
    /// Keep the first visible line at the same distance from the top. Scaling
    /// the scroll alone loses the lines added or removed above it by wrapping.
    pub(crate) fn zoom_at(&mut self, zoom: f32, top: f32, viewport: (f32, f32), scale: f32) -> f32 {
        let old = self.zoom;
        let anchor = if top > 0.0 && zoom != old {
            self.reading_line(top)
        } else {
            None
        };
        self.set_zoom(zoom);
        let scaled = top * self.zoom / old;
        let Some((position, distance)) = anchor else {
            return scaled;
        };
        // Lay out once, before either backend chooses which tiles to paint.
        self.last_size = Some(layout_size(viewport.0, viewport.1, scale, self.zoom));
        self.relayout_now();
        let caret = self.caret_at(position, Affinity::Downstream, false);
        let y = if caret.valid {
            (caret.y - distance * self.zoom).max(0.0)
        } else {
            scaled
        };
        self.visible_scroll_y = y / self.zoom;
        y
    }

    fn reading_line(&self, top: f32) -> Option<((NodeId, usize), f32)> {
        let doc = &self.email.as_ref()?.document;
        let y = top / self.zoom;
        self.unit_order
            .iter()
            .filter_map(|&id| {
                let inline = text::inline(doc, id)?;
                let node = doc.get_node(id)?;
                let layout = node.final_layout();
                let origin = node.absolute_position(0.0, 0.0).y;
                if origin + layout.size.height <= y || origin > y + self.visible_height {
                    return None;
                }
                let base = origin + layout.border.top + layout.padding.top + inline.block_offset;
                let line = inline.layout.lines().find(|line| {
                    !line.text_range().is_empty()
                        && base + line.metrics().block_max_coord / inline.layout.scale() > y
                })?;
                let position = (id, line.text_range().start);
                let caret = self.caret_at(position, Affinity::Downstream, false);
                let distance = caret.y / self.zoom - y;
                (caret.valid && distance < self.visible_height).then_some((position, distance))
            })
            .min_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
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
        let Some(from) = self.selection_focus.or_else(|| {
            self.unit_order.iter().find_map(|&id| {
                let inline = text::inline(&email.document, id)?;
                (!inline.text.is_empty()).then_some((id, 0))
            })
        }) else {
            return;
        };
        let Some((id, cursor)) = text::move_cursor(
            &email.document,
            &self.unit_order,
            from,
            self.focus_affinity,
            key,
            mods.control || mods.alt || mods.meta,
        ) else {
            return;
        };
        let focus = (id, cursor.index());
        let anchor = if mods.shift {
            self.selection_anchor.unwrap_or(from)
        } else {
            focus
        };
        self.selection_anchor = Some(anchor);
        self.selection_focus = Some(focus);
        self.focus_affinity = cursor.affinity();
        email
            .document
            .set_text_selection(anchor.0, anchor.1, focus.0, focus.1);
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
            email.section_changes(section);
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
            self.focus_affinity = Affinity::Upstream;
            self.paint_dirty = true;
            let caret = self.caret_at((id, start), Affinity::Downstream, false);
            caret.valid.then_some(caret.y)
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
        let sought = Sought::new(&self.find_query);
        if sought.is_empty() {
            return;
        }
        for run in details::searchable(&email.document) {
            if self.find_matches.len() >= 2000 {
                break;
            }
            match run {
                Searchable::Shown(id) => {
                    if let Some(inline) = text::inline(&email.document, id) {
                        self.find_matches.extend(
                            text::matches(inline, &sought)
                                .take(2000 - self.find_matches.len())
                                .map(|r| FindMatch::Shown(id, r.start, r.end)),
                        );
                    }
                }
                Searchable::Hidden { details, blocks } => {
                    for block in blocks {
                        let found =
                            text_search::places(&block, block.char_indices(), &sought, true)
                                .count();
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
    fn caret_at(
        &self,
        (id, offset): (NodeId, usize),
        affinity: Affinity,
        handle: bool,
    ) -> crate::ReaderCaret {
        let Some(node) = self.email.as_ref().and_then(|e| e.document.get_node(id)) else {
            return Default::default();
        };
        let Some(inline) = node
            .element_data()
            .and_then(|e| e.inline_layout_data.as_ref())
        else {
            return Default::default();
        };
        let cursor = if handle {
            text::handle_cursor(inline, offset, affinity)
        } else {
            Cursor::from_byte_index(&inline.layout, offset, affinity)
        };
        let rect = cursor.geometry(&inline.layout, 1.0);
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
                + inline.block_offset
                + rect.y0 as f32 / inline.layout.scale())
                * self.zoom,
            height: (rect.y1 - rect.y0) as f32 / inline.layout.scale() * self.zoom,
            valid: true,
        }
    }
    pub fn focus_caret(&self) -> crate::ReaderCaret {
        self.selection_focus
            .map(|focus| self.caret_at(focus, self.focus_affinity, false))
            .unwrap_or_default()
    }
    pub fn selection_carets(&self) -> (crate::ReaderCaret, crate::ReaderCaret) {
        let (Some(anchor), Some(focus)) = (self.selection_anchor, self.selection_focus) else {
            return Default::default();
        };
        if anchor == focus {
            return (self.focus_caret(), self.focus_caret());
        }
        // Each handle belongs to the selected side of its boundary, even
        // when the next character is on the other side of a directional run.
        let (start, end) = ordered_positions(&self.unit_order, anchor, focus);
        (
            self.caret_at(start, Affinity::Downstream, true),
            self.caret_at(end, Affinity::Upstream, true),
        )
    }
    /// Highlight rectangles for the current text selection in logical reader
    /// coordinates (scaled by `self.zoom`), filtered to the visible viewport
    /// plus a small buffer so active drags on the CPU renderer can show live
    /// feedback without re-rasterizing full tiles on every pointer move.
    pub fn selection_rects(&self) -> Vec<crate::ReaderRect> {
        let Some(email) = self.email.as_ref() else {
            return Vec::new();
        };
        let (ranges, selection_end) = email.document.get_text_selection_ranges_and_end();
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
            let base_y = origin.y + layout.border.top + layout.padding.top + inline.block_offset;
            let scale = inline.layout.scale().max(f32::EPSILON);
            let atomic = node
                .primary_styles()
                .is_some_and(|style| style.clone_display().outside() == DisplayOutside::Inline);
            let continues = Some(id) != selection_end && !atomic;
            for (_, bbox) in
                blitz_paint::text_selection_rects(&inline.layout, start, end, continues)
            {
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
    pub(crate) fn selection_bookmark(&self) -> Option<SelectionBookmark> {
        let email = self.email.as_ref()?;
        let save = |(id, at): (NodeId, usize)| {
            let block = self.unit_order.iter().position(|&n| n == id)?;
            let inline = text::inline(&email.document, id)?;
            let at = inline.text.floor_char_boundary(at.min(inline.text.len()));
            Some((block, inline.document_char_indices(0..at).count()))
        };
        Some(SelectionBookmark {
            anchor: save(self.selection_anchor?)?,
            focus: save(self.selection_focus?)?,
            affinity: self.focus_affinity,
            text: self.selected_text(),
        })
    }

    /// Select what was selected when `bookmark` was made. Nothing is selected if
    /// the message has other words there by now, as after it was translated.
    pub(crate) fn restore_selection(&mut self, bookmark: Option<SelectionBookmark>) {
        let (Some(b), Some(email)) = (bookmark, self.email.as_mut()) else {
            return;
        };
        let restore = |(block, at): (usize, usize), affinity| {
            let id = *self.unit_order.get(block)?;
            let inline = text::inline(&email.document, id)?;
            let mut chars = inline.document_char_indices(0..inline.text.len());
            let offset = if at > 0 && affinity == Affinity::Upstream {
                let (i, c) = chars.nth(at - 1)?;
                i + c.len_utf8()
            } else {
                chars.nth(at).map_or(inline.text.len(), |(i, _)| i)
            };
            Some((id, offset))
        };
        let anchor_side = match b.anchor.cmp(&b.focus) {
            std::cmp::Ordering::Less => Affinity::Downstream,
            std::cmp::Ordering::Greater => Affinity::Upstream,
            std::cmp::Ordering::Equal => b.affinity,
        };
        if let (Some((a, ai)), Some((f, fi))) =
            (restore(b.anchor, anchor_side), restore(b.focus, b.affinity))
        {
            email.document.set_text_selection(a, ai, f, fi);
            self.selection_anchor = Some((a, ai));
            self.selection_focus = Some((f, fi));
            self.focus_affinity = b.affinity;
            self.paint_dirty = true;
        }
        if self.selected_text() != b.text {
            self.clear_selection();
        }
    }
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
