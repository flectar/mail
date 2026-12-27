//! Map between document bytes and the editor's shaped paragraphs. A hard
//! break belongs to neither adjacent line. A soft wrap stays in one line.
use super::paragraph::{
    self, Alignment, ParagraphDirection, ParagraphStyle, snap_grapheme, valid_offset,
};
use cosmic_text::{
    Action, Affinity, Align, Attrs, AttrsList, Buffer, BufferLine, Cursor, Direction, Edit, Editor,
    FontSystem, LayoutRun, LineEnding, Motion, Selection, Shaping,
};
use std::ops::Range;
use unicode_bidi::Level;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const UI_FONT_FAMILY: &str = "Google Sans Flex";

pub(super) fn text_direction(direction: ParagraphDirection) -> Direction {
    match direction {
        ParagraphDirection::Auto => Direction::Auto,
        ParagraphDirection::Ltr => Direction::LeftToRight,
        ParagraphDirection::Rtl => Direction::RightToLeft,
    }
}

#[derive(Default)]
pub(super) struct Paragraphs {
    pub(super) text: String,
    pub(super) preedit: Range<usize>,
    ranges: Vec<Range<usize>>,
    // A vertical move through a short or empty line retains the original x.
    column: Option<(Cursor, f32)>,
}

pub(super) struct RichLine {
    text: String,
    attrs: AttrsList,
    align: Option<Align>,
    direction: Direction,
}

/// The wavy line under a misspelled word on one visual line, in physical pixels, with the
/// line's extent and the word's byte range for finding the word under the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Squiggle {
    pub(super) left: f32,
    pub(super) right: f32,
    pub(super) baseline: f32,
    pub(super) top: f32,
    pub(super) bottom: f32,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Paragraphs {
    /// The styled spans already include preedit. Object spaces have the
    /// same UTF-8 length as their placeholders in the document. `rtl_at`
    /// tells whether the line at a document byte goes from right to left, or
    /// without one the interface.
    pub(super) fn lines(
        &mut self,
        spans: &[(&str, Attrs<'_>)],
        default_attrs: &Attrs<'_>,
        preedit: Range<usize>,
        format_at: impl Fn(usize) -> ParagraphStyle,
        rtl_at: impl Fn(Option<usize>) -> bool,
    ) -> Vec<RichLine> {
        self.column = None;
        self.text.clear();
        self.text
            .reserve(spans.iter().map(|(span, _)| span.len()).sum());
        let mut styles = Vec::with_capacity(spans.len());
        for (span, attrs) in spans {
            let start = self.text.len();
            self.text.push_str(span);
            styles.push((start..self.text.len(), attrs));
        }
        self.preedit = preedit;
        self.ranges.clear();
        self.ranges
            .extend(paragraph::lines(&self.text).map(|(line, _)| line));
        let mut first = 0;
        let mut lines = Vec::<RichLine>::with_capacity(self.ranges.len());
        let mut above = 0;
        for line in &self.ranges {
            while styles
                .get(first)
                .is_some_and(|(span, _)| span.end <= line.start)
            {
                first += 1;
            }
            let mut attrs = AttrsList::new(default_attrs);
            for (span, style) in styles[first..]
                .iter()
                .take_while(|(span, _)| span.start < line.end)
            {
                let start = span.start.max(line.start);
                let end = span.end.min(line.end);
                if start < end && **style != attrs.defaults() {
                    attrs.add_span(start - line.start..end - line.start, style);
                }
            }
            let start = self.document_byte(line.start);
            let style = format_at(start);
            let mut direction = text_direction(style.direction);
            // An empty line has no letter to follow, so the caret stays on
            // the side of the paragraph above, where the writer was. With
            // nothing above it starts where the interface does.
            if line.is_empty()
                && direction == Direction::Auto
                && match lines.last().map(|line| line.direction) {
                    None => rtl_at(None),
                    Some(Direction::Auto) => rtl_at(Some(above)),
                    Some(chosen) => chosen == Direction::RightToLeft,
                }
            {
                direction = Direction::RightToLeft;
            }
            above = start;
            lines.push(RichLine {
                text: self.text[line.clone()].to_owned(),
                attrs,
                align: match style.align {
                    Alignment::Auto => None,
                    Alignment::Left => Some(Align::Left),
                    Alignment::Center => Some(Align::Center),
                    Alignment::Right => Some(Align::Right),
                },
                direction,
            });
        }
        lines
    }

    pub(super) fn cursor(&self, visual_offset: i32) -> Cursor {
        let at = valid_offset(&self.text, visual_offset);
        let line = self
            .ranges
            .partition_point(|range| range.start <= at)
            .saturating_sub(1);
        let index = self
            .ranges
            .get(line)
            .map_or(0, |range| (at - range.start).min(range.len()));
        Cursor::new(line, index)
    }

    fn document_byte(&self, visual: usize) -> usize {
        visual
            - visual
                .saturating_sub(self.preedit.start)
                .min(self.preedit.len())
    }

    pub(super) fn document_offset(&self, cursor: Cursor) -> i32 {
        let visual = self
            .ranges
            .get(cursor.line)
            .map_or(self.text.len(), |range| {
                range.start + cursor.index.min(range.len())
            });
        i32::try_from(self.document_byte(visual)).unwrap_or(i32::MAX)
    }

    /// Hit testing can see several glyphs for one emoji, especially across
    /// fallback fonts. Snap before handing the cursor back to either editor.
    pub(super) fn snap(&self, cursor: Cursor) -> Cursor {
        let Some(range) = self.ranges.get(cursor.line) else {
            return cursor;
        };
        let line = &self.text[range.clone()];
        let index = snap_grapheme(
            line,
            line.floor_char_boundary(cursor.index.min(line.len())),
            cursor.affinity == Affinity::Before,
        );
        Cursor { index, ..cursor }
    }

    pub(super) fn pointer(
        &mut self,
        editor: &mut Editor<'_>,
        fonts: &mut FontSystem,
        action: Action,
    ) {
        self.column = None;
        editor.action(fonts, action);
        let cursor = match action {
            Action::Click { x, y } | Action::Drag { x, y } => {
                editor.with_buffer(|buffer| self.hit(buffer, x as f32, y as f32))
            }
            _ => None,
        };
        editor.set_cursor(cursor.unwrap_or_else(|| self.snap(editor.cursor())));
    }

    /// The cursor closest to a point. Around the rows that is where a row or the text starts or
    /// ends, and not a side of the letter there.
    pub(super) fn hit(&self, buffer: &Buffer, x: f32, y: f32) -> Option<Cursor> {
        let mut last = None;
        for run in buffer.layout_runs() {
            let (top, bottom) = (run.line_top, run.line_top + run.line_height);
            if y < bottom {
                let row = Row::new(buffer, run);
                return if y < top {
                    Some(row.end(buffer, false))
                } else if let Some(gap) = row.gap_beyond(x) {
                    Some(row.cursor(buffer, gap))
                } else {
                    buffer.hit(x, y).map(|cursor| self.snap(cursor))
                };
            }
            last = Some(run);
        }
        last.map(|run| Row::new(buffer, run).end(buffer, true))
    }

    pub(super) fn navigate(
        &mut self,
        editor: &mut Editor<'_>,
        fonts: &mut FontSystem,
        motion: Motion,
    ) {
        let cursor = editor.cursor();
        let column = self.column.take();
        // A glyph index is not a column when the next line has another
        // direction, typeface or alignment. Hit the adjacent row at x.
        if matches!(motion, Motion::Up | Motion::Down)
            && let Some((next, x)) = editor.with_buffer(|buffer| {
                let (x, y, height) = caret(buffer, cursor)?;
                let x = column
                    .filter(|(last, _)| *last == cursor)
                    .map_or(x, |(_, x)| x);
                let target = if motion == Motion::Up {
                    y - 0.5
                } else {
                    y + height + 0.5
                };
                Some((self.hit(buffer, x, target)?, x))
            })
        {
            editor.set_cursor(next);
            self.column = Some((next, x));
            return;
        }
        // With Shift the library goes on in the order of the text, and each press selects a
        // letter more or a letter less. By sight the selected letters would jump about.
        let extends = editor.selection() != Selection::None;
        let next = match motion {
            Motion::Left | Motion::Right | Motion::LeftWord | Motion::RightWord if !extends => {
                let left = matches!(motion, Motion::Left | Motion::LeftWord);
                let by_word = matches!(motion, Motion::LeftWord | Motion::RightWord);
                editor.with_buffer(|buffer| beside(buffer, cursor, left, by_word))
            }
            _ => {
                // These two stay in the row, and the library goes to the ends of the paragraph.
                if !matches!(motion, Motion::Home | Motion::End) {
                    editor.action(fonts, Action::Motion(motion));
                }
                let at_the_end = match motion {
                    Motion::Home | Motion::ParagraphStart | Motion::BufferStart => Some(false),
                    Motion::End | Motion::ParagraphEnd | Motion::BufferEnd => Some(true),
                    _ => None,
                };
                at_the_end.and_then(|at_the_end| {
                    editor.with_buffer(|buffer| {
                        let (_, run) = caret_row(buffer, editor.cursor())?;
                        Some(Row::new(buffer, run).end(buffer, at_the_end))
                    })
                })
            }
        };
        editor.set_cursor(self.snap(next.unwrap_or_else(|| editor.cursor())));
    }

    /// One logical word can occupy several disjoint intervals on a row.
    /// Use the same physical spans for painting, tap targets and selection.
    pub(super) fn squiggles(&self, buffer: &Buffer, ranges: &[Range<usize>]) -> Vec<Squiggle> {
        let mut squiggles = Vec::new();
        if !self.preedit.is_empty() {
            return squiggles;
        }
        for range in ranges {
            let (Ok(start), Ok(end)) = (i32::try_from(range.start), i32::try_from(range.end))
            else {
                continue;
            };
            let (start, end) = (self.cursor(start), self.cursor(end));
            if start.line != end.line || start.index >= end.index {
                continue;
            }
            for run in buffer.layout_runs().filter(|run| run.line_i == start.line) {
                for (left, width) in run.highlight(start, end) {
                    squiggles.push(Squiggle {
                        left,
                        right: left + width,
                        baseline: run.line_y,
                        top: run.line_top,
                        bottom: run.line_top + run.line_height,
                        start: range.start,
                        end: range.end,
                    });
                }
            }
        }
        squiggles
    }

    /// The document stores byte offsets. Keep the side of a bidi or wrap
    /// boundary picked by a click or motion when the same offset comes back.
    pub(super) fn restore(&self, editor: &mut Editor<'_>, start: i32, end: i32) {
        let (mut anchor, mut cursor) = if self.preedit.is_empty() {
            (self.cursor(start), self.cursor(end))
        } else {
            let caret = self.cursor(i32::try_from(self.preedit.end).unwrap_or(i32::MAX));
            (caret, caret)
        };
        let collapsed = anchor == cursor;
        if let Selection::Normal(previous) = editor.selection()
            && (previous.line, previous.index) == (anchor.line, anchor.index)
        {
            anchor.affinity = previous.affinity;
        }
        let previous = editor.cursor();
        if self.preedit.is_empty() && (previous.line, previous.index) == (cursor.line, cursor.index)
        {
            cursor.affinity = previous.affinity;
        }
        editor.set_cursor(cursor);
        editor.set_selection(if collapsed {
            Selection::None
        } else {
            Selection::Normal(anchor)
        });
    }
}

/// A byte boundary can have two positions. Prefer the edge of the glyph
/// the pointer landed on, including when it is on the next visual line.
/// The engine's default position is still useful at the end of a paragraph
/// and for insertion points inside a ligature.
fn caret(buffer: &Buffer, cursor: Cursor) -> Option<(f32, f32, f32)> {
    caret_row(buffer, cursor).map(|(x, run)| (x, run.line_top, run.line_height))
}

/// The row the caret is on, and how far along it.
pub(super) fn caret_row(buffer: &Buffer, cursor: Cursor) -> Option<(f32, LayoutRun<'_>)> {
    let mut fallback = None;
    let mut beside = None;
    for run in buffer
        .layout_runs()
        .skip_while(|r| r.line_i < cursor.line)
        .take_while(|r| r.line_i == cursor.line)
    {
        if run.glyphs.is_empty() {
            let width = buffer.size().0.unwrap_or_default();
            let x = match buffer.lines[cursor.line].align() {
                Some(Align::Center) => width / 2.0,
                Some(Align::Right) => width,
                None if run.rtl => width,
                _ => 0.0,
            };
            return Some((x, run));
        }
        // Several glyphs can draw one letter, as Hindi and Thai vowels do
        // beside their consonant. The caret goes on the outside of them all.
        let before = cursor.affinity == Affinity::Before;
        let edge = run
            .glyphs
            .iter()
            .filter(|g| {
                if before {
                    g.end == cursor.index
                } else {
                    g.start == cursor.index
                }
            })
            .map(|g| {
                let right = before != g.level.is_rtl();
                (right, if right { g.x + g.w } else { g.x })
            })
            .reduce(|(right, x), (_, other)| {
                (right, if right { x.max(other) } else { x.min(other) })
            });
        if let Some((_, x)) = edge {
            return Some((x, run));
        }
        if fallback.is_some() {
            continue;
        }
        // Without a letter on its side the cursor is where the row starts or ends.
        let range = glyph_range(&run);
        if cursor.index == if before { range.start } else { range.end } {
            fallback = Some((row_edge(&run, !before), run));
        } else if let Some(x) = run.cursor_position(&cursor) {
            fallback = Some((x, run));
        } else if range.end < cursor.index || beside.is_none() {
            // Blanks are left out where a row ends and where the text starts.
            beside = Some((row_edge(&run, range.end < cursor.index), run));
        }
    }
    fallback.or(beside)
}

/// How far along it a row starts or ends.
fn row_edge(run: &LayoutRun<'_>, at_the_end: bool) -> f32 {
    let glyphs = run.glyphs.iter();
    let edge = if at_the_end == run.rtl {
        glyphs.map(|g| g.x).reduce(f32::min)
    } else {
        glyphs.map(|g| g.x + g.w).reduce(f32::max)
    };
    edge.unwrap_or_default()
}

/// What of its line is drawn on a row.
fn glyph_range(run: &LayoutRun<'_>) -> Range<usize> {
    let start = run.glyphs.iter().map(|g| g.start).min();
    let end = run.glyphs.iter().map(|g| g.end).max();
    start.unwrap_or(0)..end.unwrap_or(0)
}

/// A letter with all the glyphs it's drawn with.
struct Letter {
    range: Range<usize>,
    left: f32,
    right: f32,
    level: Level,
}

/// A row and its letters from the left, which has a gap before each of them and one after the
/// last. An arrow key leads to the next gap on its side. Where two directions meet, the gap is
/// beside two places in the text, and each of these is beside a second gap, so the caret could go
/// back and forth between them. As in the text fields each gap has one place here and each place
/// one gap (`bidi_cursor.rs` in our copy of Slint's core).
struct Row<'a> {
    run: LayoutRun<'a>,
    letters: Vec<Letter>,
    /// What of its line is on the row, with the blanks that aren't drawn at both ends of the line.
    range: Range<usize>,
}

impl<'a> Row<'a> {
    fn new(buffer: &Buffer, run: LayoutRun<'a>) -> Self {
        let mut range = glyph_range(&run);
        let mut rows = buffer
            .layout_runs()
            .filter(|row| row.line_i == run.line_i)
            .map(|row| row.line_top);
        let first = rows.next();
        if first == Some(run.line_top) {
            range.start = 0;
        }
        if rows.last().or(first) == Some(run.line_top) {
            range.end = run.text.len();
        }
        let mut letters = Vec::<Letter>::new();
        for glyph in run.glyphs.iter().filter(|g| g.w > 0.0) {
            let start = snap_grapheme(run.text, glyph.start, false);
            let text = &run.text[start..snap_grapheme(run.text, glyph.end, true)];
            // A ligature draws several letters, and shares its width out among them.
            let width = glyph.w / text.graphemes(true).count() as f32;
            for (index, (at, letter)) in text.grapheme_indices(true).enumerate() {
                let range = start + at..start + at + letter.len();
                let left = if glyph.level.is_rtl() {
                    glyph.x + glyph.w - (index + 1) as f32 * width
                } else {
                    glyph.x + index as f32 * width
                };
                match letters.iter_mut().rfind(|letter| letter.range == range) {
                    Some(letter) => {
                        letter.left = letter.left.min(left);
                        letter.right = letter.right.max(left + width);
                    }
                    None => letters.push(Letter {
                        range,
                        left,
                        right: left + width,
                        level: glyph.level,
                    }),
                }
            }
        }
        letters.sort_by(|a, b| a.left.total_cmp(&b.left));
        Self {
            run,
            letters,
            range,
        }
    }

    /// The letters on both sides of a gap.
    fn around(&self, gap: usize) -> [Option<&Letter>; 2] {
        [gap.checked_sub(1), Some(gap)].map(|index| self.letters.get(index?))
    }

    /// The gap a caret shows in.
    fn gap(&self, x: f32) -> usize {
        self.letters
            .partition_point(|letter| (letter.left + letter.right) / 2.0 < x)
    }

    /// The gap at the end of the row that `x` is beyond, if it is.
    fn gap_beyond(&self, x: f32) -> Option<usize> {
        if self.letters.first().is_some_and(|letter| x < letter.left) {
            return Some(0);
        }
        self.letters
            .last()
            .is_some_and(|letter| x > letter.right)
            .then_some(self.letters.len())
    }

    /// The next gap on that side.
    fn next_gap(&self, gap: usize, left: bool) -> Option<usize> {
        if left {
            gap.checked_sub(1)
        } else {
            (gap < self.letters.len()).then_some(gap + 1)
        }
    }

    /// The cursor at the place in the text that a gap has.
    fn cursor(&self, buffer: &Buffer, gap: usize) -> Cursor {
        let beside = |letter: &Letter, on_its_left: bool| {
            let at_its_start = on_its_left != letter.level.is_rtl();
            let index = if at_its_start {
                letter.range.start
            } else {
                letter.range.end
            };
            Cursor::new_with_affinity(self.run.line_i, index, Affinity::from_after(at_its_start))
        };
        let letter = match self.around(gap) {
            // One text is set into the other. The gap has the place in the outer one.
            [Some(before), Some(after)] => {
                return if before.level <= after.level {
                    beside(before, false)
                } else {
                    beside(after, true)
                };
            }
            [Some(before), None] => beside(before, false),
            [None, Some(after)] => beside(after, true),
            [None, None] => return Cursor::new(self.run.line_i, self.range.start),
        };
        // At both ends of the row this is where the row starts or ends in the text. A row that
        // breaks inside a word has the word's letter there.
        let at_the_end = (gap == 0) == self.run.rtl;
        let index = if at_the_end {
            self.range.end
        } else {
            self.range.start
        };
        [at_the_end, !at_the_end]
            .map(|before| {
                let affinity = Affinity::from_before(before);
                Cursor::new_with_affinity(self.run.line_i, index, affinity)
            })
            .into_iter()
            .find(|cursor| self.shows(buffer, *cursor, gap))
            .unwrap_or(letter)
    }

    /// Whether a cursor's caret is in this gap.
    fn shows(&self, buffer: &Buffer, cursor: Cursor, gap: usize) -> bool {
        caret_row(buffer, cursor)
            .is_some_and(|(x, run)| run.line_top == self.run.line_top && self.gap(x) == gap)
    }

    fn outer_gap(&self, at_the_end: bool) -> usize {
        if at_the_end == self.run.rtl {
            0
        } else {
            self.letters.len()
        }
    }

    /// The cursor where the row starts or ends.
    fn end(&self, buffer: &Buffer, at_the_end: bool) -> Cursor {
        self.cursor(buffer, self.outer_gap(at_the_end))
    }

    /// Whether a caret that goes on to that side has come past a word in this gap.
    fn is_past_a_word(&self, gap: usize, left: bool) -> bool {
        let word = |letter: &Letter| {
            let mut words = self.run.text.unicode_word_indices();
            words
                .find(|(start, word)| (*start..start + word.len()).contains(&letter.range.start))
                .map(|(start, word)| start..start + word.len())
        };
        let mut around = self.around(gap);
        if left {
            around.reverse();
        }
        let [passed, next] = around;
        let Some(passed) = passed.and_then(word) else {
            return false;
        };
        match next {
            Some(next) => word(next) != Some(passed),
            // A long word goes on on the next row.
            None if left == self.run.rtl => passed.end <= self.range.end,
            None => passed.start >= self.range.start,
        }
    }
}

/// The cursor in the next gap on that side, or in the next one after a word. `None` at the end of
/// the text.
fn beside(buffer: &Buffer, cursor: Cursor, left: bool, by_word: bool) -> Option<Cursor> {
    let (x, run) = caret_row(buffer, cursor)?;
    let mut row = Row::new(buffer, run);
    let mut gap = row.gap(x);
    let mut last = row.cursor(buffer, gap);
    let mut beside = None;
    loop {
        if let Some(next) = row.next_gap(gap, left) {
            gap = next;
        } else {
            let (top, forward) = (row.run.line_top, left == row.run.rtl);
            let mut runs = buffer.layout_runs();
            let next = if forward {
                runs.find(|run| run.line_top > top)
            } else {
                runs.take_while(|run| run.line_top < top).last()
            };
            let Some(next) = next else {
                return beside;
            };
            row = Row::new(buffer, next);
            gap = row.outer_gap(!forward);
        }
        let next = row.cursor(buffer, gap);
        // Inside a word one row ends where the next one starts, and a letter drawn with several
        // glyphs can be on both.
        if (next.line, next.index) == (last.line, last.index) || !row.shows(buffer, next, gap) {
            continue;
        }
        last = next;
        beside = Some(next);
        let is_at_an_end = next.index == 0 || next.index == row.run.text.len();
        if !by_word || is_at_an_end || row.is_past_a_word(gap, left) {
            return beside;
        }
    }
}

/// Left and Right collapse to a physical edge. A selected address inside
/// an Arabic line can run in the opposite direction to the paragraph.
pub(super) fn selection_edge(
    buffer: &Buffer,
    mut start: Cursor,
    mut end: Cursor,
    left: bool,
) -> Cursor {
    start.affinity = Affinity::After;
    end.affinity = Affinity::Before;
    let start_on_left = match (caret(buffer, start), caret(buffer, end)) {
        (Some((x, y, _)), Some((other_x, other_y, _))) if y == other_y => x <= other_x,
        _ => !buffer
            .lines
            .get(start.line)
            .and_then(BufferLine::shape_opt)
            .is_some_and(|s| s.rtl),
    };
    let edge = if start_on_left == left { start } else { end };
    caret_row(buffer, edge).map_or(edge, |(x, run)| {
        let row = Row::new(buffer, run);
        row.cursor(buffer, row.gap(x))
    })
}

/// Keeps the shaped lines an edit left alone. Only the changed middle is
/// replaced, so typing reshapes one paragraph instead of the whole draft.
/// Returns the indexes of the new lines.
pub(super) fn replace_changed_lines(
    buffer: &mut Buffer,
    lines: Vec<RichLine>,
) -> std::ops::Range<usize> {
    let unchanged = |line: &BufferLine, wanted: &RichLine| {
        line.text() == wanted.text
            && line.attrs_list() == &wanted.attrs
            && line.ending() == LineEnding::default()
            && line.align() == wanted.align
            && line.direction() == wanted.direction
    };
    let prefix = buffer
        .lines
        .iter()
        .zip(&lines)
        .take_while(|(line, wanted)| unchanged(line, wanted))
        .count();
    let available = buffer.lines.len().min(lines.len()) - prefix;
    let suffix = buffer
        .lines
        .iter()
        .rev()
        .zip(lines.iter().rev())
        .take(available)
        .take_while(|(line, wanted)| unchanged(line, wanted))
        .count();
    let old_end = buffer.lines.len() - suffix;
    let new_end = lines.len() - suffix;
    let replacement = lines.into_iter().take(new_end).skip(prefix).map(|wanted| {
        let mut line = BufferLine::new(
            wanted.text,
            LineEnding::default(),
            wanted.attrs,
            Shaping::Advanced,
        );
        line.set_align(wanted.align);
        line.set_direction(wanted.direction);
        line
    });
    buffer.lines.splice(prefix..old_end, replacement);
    prefix..new_end
}

#[cfg(test)]
mod tests {
    use super::*;
    use ParagraphDirection::{Auto, Ltr, Rtl};
    use cosmic_text::{Metrics, Weight, Wrap};

    const SAMPLE: &str = "Ada (موعد) 12:30";

    fn layout(
        text: &str,
        width: f32,
        format: impl Fn(usize) -> ParagraphStyle,
    ) -> (FontSystem, Editor<'static>, Paragraphs) {
        let mut fonts = FontSystem::new();
        let mut buffer = Buffer::new(&mut fonts, Metrics::new(16., 22.));
        buffer.set_size(Some(width), None);
        buffer.set_wrap(Wrap::WordOrGlyph);
        let mut map = Paragraphs::default();
        let base = Attrs::new();
        let rtl_at = |at: Option<usize>| {
            let line = at.and_then(|at| text[at..].lines().next());
            unicode_bidi::get_base_direction(line.unwrap_or_default())
                == unicode_bidi::Direction::Rtl
        };
        let lines = map.lines(&[(text, base.clone())], &base, 0..0, format, rtl_at);
        for i in replace_changed_lines(&mut buffer, lines) {
            buffer.line_layout(&mut fonts, i);
        }
        buffer.shape_until_scroll(&mut fonts, false);
        (fonts, Editor::new(buffer), map)
    }

    #[test]
    fn isolated_time_keeps_its_visual_order_and_original_byte_offsets() {
        let mut fonts = FontSystem::new();
        let mut buffer = Buffer::new(&mut fonts, Metrics::new(16., 22.));
        buffer.set_size(Some(400.), None);
        let mut map = Paragraphs::default();
        let base = Attrs::new();
        let mut time = base.clone();
        time.isolate = Some(text_direction(Ltr));
        let spans = [
            ("موعد ", base.clone()),
            ("12:30 ", time.clone()),
            ("UTC", time.weight(Weight::BOLD)),
            (" غداً", base.clone()),
        ];
        let lines = map.lines(&spans, &base, 0..0, |_| ParagraphStyle::default(), |_| true);
        replace_changed_lines(&mut buffer, lines);
        buffer.shape_until_scroll(&mut fonts, false);
        let run = buffer.layout_runs().next().unwrap();
        assert!(run.rtl);
        assert_eq!(run.text, "موعد 12:30 UTC غداً");
        let start = run.text.find("12:30").unwrap();
        let end = start + "12:30 UTC".len();
        let mut glyphs: Vec<_> = run
            .glyphs
            .iter()
            .filter(|g| (start..end).contains(&g.start))
            .collect();
        glyphs.sort_by(|a, b| a.x.total_cmp(&b.x));
        assert_eq!(
            glyphs.iter().map(|g| g.start).collect::<Vec<_>>(),
            (start..end).collect::<Vec<_>>()
        );
        for g in glyphs {
            assert!(!g.level.is_rtl());
            let hit = buffer
                .hit(g.x + g.w * 0.25, run.line_top + run.line_height * 0.5)
                .unwrap();
            assert_eq!(hit.index, g.start);
        }
    }

    /// A line of `spans` as the editor lays it out.
    fn styled_line(
        fonts: &mut FontSystem,
        spans: &[(&str, Attrs<'_>)],
        direction: ParagraphDirection,
    ) -> Buffer {
        let mut buffer = Buffer::new(fonts, Metrics::new(16., 22.));
        buffer.set_size(Some(400.), None);
        let format = |_| ParagraphStyle {
            direction,
            ..ParagraphStyle::default()
        };
        let lines = Paragraphs::default().lines(spans, &Attrs::new(), 0..0, format, |_| false);
        replace_changed_lines(&mut buffer, lines);
        buffer.shape_until_scroll(fonts, false);
        buffer
    }

    /// The letters of the first line from left to right.
    fn painted(buffer: &Buffer) -> String {
        let run = buffer.layout_runs().next().unwrap();
        let mut glyphs: Vec<_> = run.glyphs.iter().collect();
        glyphs.sort_by(|a, b| a.x.total_cmp(&b.x));
        glyphs.iter().map(|g| &run.text[g.start..g.end]).collect()
    }

    #[test]
    fn an_isolate_keeps_its_place_beside_text_without_a_space() {
        // The order Chromium paints, in a left-to-right and a right-to-left
        // paragraph.
        type Spans = &'static [(&'static str, Option<ParagraphDirection>)];
        let cases: [(Spans, &str, &str); 7] = [
            (&[("שלום", Some(Rtl)), ("!", Some(Ltr))], "םולש!", "!םולש"),
            (&[("שלום", None), ("abc", Some(Ltr))], "םולשabc", "abcםולש"),
            (&[("abc", None), ("def", Some(Ltr))], "abcdef", "defabc"),
            (&[("+966", Some(Ltr)), ("55", None)], "+96655", "55+966"),
            (
                &[("דנה", Some(Rtl)), ("(Dana)", Some(Ltr))],
                "הנד(Dana)",
                "(Dana)הנד",
            ),
            (
                &[("אב", None), ("גד", Some(Rtl)), ("הו", None)],
                "והדגבא",
                "והדגבא",
            ),
            (
                &[
                    ("12", None),
                    ("34", Some(Rtl)),
                    ("אב", None),
                    ("ג", Some(Ltr)),
                ],
                "1234באג",
                "גבא3412",
            ),
        ];
        let mut fonts = FontSystem::new();
        for (spans, ltr, rtl) in cases {
            let spans: Vec<_> = spans
                .iter()
                .map(|&(text, isolate)| {
                    let mut attrs = Attrs::new();
                    attrs.isolate = isolate.map(text_direction);
                    (text, attrs)
                })
                .collect();
            assert_eq!(painted(&styled_line(&mut fonts, &spans, Ltr)), ltr);
            assert_eq!(painted(&styled_line(&mut fonts, &spans, Rtl)), rtl);
        }
    }

    #[test]
    fn a_change_of_style_inside_a_word_changes_only_its_own_letters() {
        use cosmic_text::UnderlineStyle;
        let base = Attrs::new();
        let bold = base.clone().weight(Weight::BOLD);
        let mut fonts = FontSystem::new();
        // From right to left, a style's letters go on the left of those before
        // them (pop-os/cosmic-text#564).
        for (first, second, expected) in [
            (("שלום", bold.clone()), (",", base.clone()), ",םולש"),
            (("ה", base.clone()), ("פגישה", bold.clone()), "השיגפה"),
        ] {
            let line = styled_line(&mut fonts, &[first, second], Rtl);
            assert_eq!(painted(&line), expected);
        }
        let line = styled_line(&mut fonts, &[("hel", bold), ("lo", base.clone())], Ltr);
        let weights: Vec<_> = line.layout_runs().flat_map(|run| run.glyphs).collect();
        let weights: Vec<_> = weights.iter().map(|g| g.font_weight).collect();
        assert_eq!(weights[..3], [Weight::BOLD; 3]);
        assert_eq!(weights[3..], [Weight::NORMAL; 2]);
        // An underline ends with its word.
        let underlined = base.clone().underline(UnderlineStyle::Single);
        let spans = [
            ("one", underlined.clone()),
            (" two ", base),
            ("six", underlined),
        ];
        let line = styled_line(&mut fonts, &spans, Ltr);
        let run = line.layout_runs().next().unwrap();
        let lines: Vec<_> = run
            .decorations
            .iter()
            .map(|d| d.glyph_range.clone())
            .collect();
        assert_eq!(lines, [0..3, 8..11]);
    }

    #[test]
    fn a_long_link_in_an_arabic_paragraph_is_drawn_whole() {
        let text = "راجع https://example.org/abcdefghijklmnopqrstuvwxyz0123456789";
        let (_, editor, _) = layout(text, 120., |_| ParagraphStyle::default());
        editor.with_buffer(|buffer| {
            let glyphs: Vec<_> = buffer.layout_runs().flat_map(|run| run.glyphs).collect();
            for (at, letter) in text.char_indices().filter(|(_, letter)| *letter != ' ') {
                let is_drawn = glyphs.iter().any(|g| (g.start..g.end).contains(&at));
                assert!(is_drawn, "{letter} at {at}");
            }
        });
    }

    #[test]
    fn an_isolated_name_cannot_choose_the_surrounding_paragraph_direction() {
        let mut fonts = FontSystem::new();
        let mut buffer = Buffer::new(&mut fonts, Metrics::new(16., 22.));
        buffer.set_size(Some(400.), None);
        let base = Attrs::new();
        let mut map = Paragraphs::default();
        for (name, direction, greeting, rtl) in [
            ("Ada", Ltr, " مرحباً", true),
            ("علي", Rtl, " Hello", false),
            ("علي", Auto, " Hello", false),
        ] {
            let mut isolated = base.clone();
            isolated.isolate = Some(text_direction(direction));
            let spans = [(name, isolated), (greeting, base.clone())];
            let lines = map.lines(&spans, &base, 0..0, |_| ParagraphStyle::default(), |_| true);
            assert_eq!(replace_changed_lines(&mut buffer, lines), 0..1);
            buffer.line_layout(&mut fonts, 0);
            buffer.shape_until_scroll(&mut fonts, false);
            let run = buffer.layout_runs().next().unwrap();
            assert_eq!(run.rtl, rtl);
            assert_eq!(run.text, format!("{name}{greeting}"));
            for glyph in run.glyphs {
                assert!(run.text.get(glyph.start..glyph.end).is_some());
            }
        }
    }

    #[test]
    fn identical_paragraphs_can_have_opposite_base_directions_at_the_same_left_edge() {
        let text = format!("{SAMPLE}\n{SAMPLE}");
        let (_, editor, map) = layout(&text, 400., |at| ParagraphStyle {
            align: Alignment::Left,
            direction: if at == 0 { Ltr } else { Rtl },
        });
        assert_eq!(map.text, text);
        editor.with_buffer(|buffer| {
            let runs: Vec<_> = buffer.layout_runs().collect();
            assert_eq!(runs.len(), 2);
            // Logical character indices in visual order, from Chromium's
            // Range.getBoundingClientRect() with text-align:left on both.
            let expected = [
                [0, 1, 2, 3, 4, 8, 7, 6, 5, 9, 10, 11, 12, 13, 14, 15],
                [11, 12, 13, 14, 15, 10, 9, 8, 7, 6, 5, 4, 3, 0, 1, 2],
            ];
            for (i, run) in runs.iter().enumerate() {
                assert_eq!(run.text, SAMPLE);
                assert_eq!(run.rtl, i == 1);
                let mut glyphs: Vec<_> = run.glyphs.iter().collect();
                glyphs.sort_by(|a, b| a.x.total_cmp(&b.x));
                assert!(glyphs[0].x.abs() < 1.);
                let order: Vec<_> = glyphs
                    .iter()
                    .map(|g| SAMPLE[..g.start].chars().count())
                    .collect();
                assert_eq!(order, expected[i]);
            }
        });
    }

    #[test]
    fn clicks_on_either_side_of_a_bidi_boundary_survive_the_document_round_trip() {
        let text = format!("{SAMPLE}\n{SAMPLE}");
        let (mut fonts, mut editor, map) = layout(&text, 400., |at| ParagraphStyle {
            align: Alignment::Left,
            direction: if at == 0 { Ltr } else { Rtl },
        });
        // Just inside either neighbour. Each click returns the same byte,
        // but the two insertion positions are at different physical edges.
        for (line, byte) in [(0, "Ada (".len()), (1, "Ada".len())] {
            let mut xs = Vec::new();
            for side in [Affinity::Before, Affinity::After] {
                let expected = Cursor::new_with_affinity(line, byte, side);
                let (x, y, edge) = editor.with_buffer(|buffer| {
                    let run = buffer.layout_runs().nth(line).unwrap();
                    let before = side == Affinity::Before;
                    let g = run
                        .glyphs
                        .iter()
                        .find(|g| {
                            if before {
                                g.end == byte
                            } else {
                                g.start == byte
                            }
                        })
                        .unwrap();
                    let right = before != g.level.is_rtl();
                    let edge = if right { g.x + g.w } else { g.x };
                    let x = edge + if right { -0.25 * g.w } else { 0.25 * g.w };
                    (
                        x.round() as i32,
                        (run.line_top + run.line_height / 2.) as i32,
                        edge,
                    )
                });
                editor.action(&mut fonts, Action::Click { x, y });
                assert_eq!(editor.cursor(), expected);
                let at = map.document_offset(editor.cursor());
                map.restore(&mut editor, at, at);
                assert_eq!(editor.selection(), Selection::None);
                assert_eq!(editor.cursor(), expected);
                let pos = editor.with_buffer(|b| caret(b, editor.cursor()).unwrap());
                assert!((pos.0 - edge).abs() < 0.1);
                xs.push(pos.0);
            }
            assert!((xs[0] - xs[1]).abs() > 5.);
        }
    }

    #[test]
    fn the_caret_in_an_empty_line_is_on_the_side_of_the_paragraph_above() {
        let text = "\nموعد\n\n\n12:30\n\nAda\n";
        let (_, editor, map) = layout(text, 320., |_| ParagraphStyle::default());
        editor.with_buffer(|buffer| {
            let rtl: Vec<_> = buffer.layout_runs().map(|run| run.rtl).collect();
            assert_eq!(rtl, [false, true, true, true, false, false, false, false]);
            let below = map.cursor(text.find("12").unwrap() as i32 - 1);
            assert_eq!(caret(buffer, below).unwrap().0, 320.);
        });
        // A direction chosen for the line itself stays.
        let (_, editor, _) = layout("موعد\n", 320., |at| ParagraphStyle {
            direction: if at == 0 { Auto } else { Ltr },
            ..ParagraphStyle::default()
        });
        editor.with_buffer(|buffer| assert!(!buffer.layout_runs().last().unwrap().rtl));
    }

    #[test]
    fn an_empty_text_starts_where_the_interface_does() {
        let base = Attrs::new();
        for right_to_left in [false, true] {
            let lines = Paragraphs::default().lines(
                &[("\n\nAda\n", base.clone())],
                &base,
                0..0,
                |_| ParagraphStyle::default(),
                |at| at.is_none() && right_to_left,
            );
            let empty = if right_to_left {
                Direction::RightToLeft
            } else {
                Direction::Auto
            };
            assert_eq!(
                lines.iter().map(|line| line.direction).collect::<Vec<_>>(),
                [empty, empty, Direction::Auto, Direction::Auto]
            );
        }
    }

    #[test]
    fn the_caret_stays_outside_a_letter_drawn_with_several_glyphs() {
        // Hindi draws this vowel before its consonant. Without a font for
        // them both are boxes, which are two glyphs for one letter as well.
        let letter = "हि";
        for (text, rtl) in [
            (format!("a{letter}b"), false),
            (format!("م {letter}"), false),
            (format!("a\u{202e}{letter}\u{202c}b"), true),
        ] {
            let (_, editor, _) = layout(&text, 320., |_| ParagraphStyle::default());
            let start = text.find(letter).unwrap();
            let end = start + letter.len();
            editor.with_buffer(|buffer| {
                let run = buffer.layout_runs().next().unwrap();
                let glyphs = run.glyphs.iter().filter(|g| g.start == start && g.w > 0.0);
                let boxes: Vec<_> = glyphs.map(|g| (g.x, g.x + g.w)).collect();
                assert_eq!(boxes.len(), 2, "{text:?}");
                let left = boxes[0].0.min(boxes[1].0);
                let right = boxes[0].1.max(boxes[1].1);
                let at = |index, affinity| {
                    let cursor = Cursor::new_with_affinity(0, index, affinity);
                    caret(buffer, cursor).unwrap().0
                };
                let (first, last) = if rtl { (right, left) } else { (left, right) };
                assert!(
                    (at(start, Affinity::After) - first).abs() < 0.01,
                    "{text:?}"
                );
                assert!((at(end, Affinity::Before) - last).abs() < 0.01, "{text:?}");
            });
        }
    }

    #[test]
    fn selection_in_an_arabic_paragraph_keeps_an_address_in_logical_order() {
        let text = "اكتب إلى ada@example.org غداً";
        let address = "ada@example.org";
        let from = text.find(address).unwrap();
        let to = from + address.len();
        for direction in [Auto, Ltr, Rtl] {
            let (_, mut editor, map) = layout(text, 450., |_| ParagraphStyle {
                align: Alignment::Left,
                direction,
            });
            for (a, b) in [(from, to), (to, from)] {
                map.restore(&mut editor, a as i32, b as i32);
                assert_eq!(editor.copy_selection().as_deref(), Some(address));
                assert_eq!(map.document_offset(editor.cursor()), b as i32);
                let (start, end) = editor.selection_bounds().unwrap();
                editor.with_buffer(|buffer| {
                    let run = buffer.layout_runs().next().unwrap();
                    assert_eq!(run.rtl, direction != Ltr);
                    let x = |byte| run.glyphs.iter().find(|g| g.start == byte).unwrap().x;
                    assert!(x(from) < x(to - 1));
                    assert_eq!(x(0) > x(from), direction != Ltr);
                    let spans: Vec<_> = run.highlight(start, end).collect();
                    assert_eq!(spans.len(), 1);
                    let (left, width) = spans[0];
                    // The Arabic around the address goes on from the end of it at its left.
                    let places = if direction == Ltr {
                        [from, to]
                    } else {
                        [to, from]
                    };
                    for (side, x) in [(true, left), (false, left + width)] {
                        let edge = selection_edge(buffer, start, end, side);
                        assert_eq!(edge.index, places[usize::from(!side)]);
                        assert!((caret(buffer, edge).unwrap().0 - x).abs() < 0.01);
                    }
                    let arabic = (Cursor::new(0, 0), Cursor::new(0, "اكتب".len()));
                    assert_eq!(
                        selection_edge(buffer, arabic.0, arabic.1, true).index,
                        arabic.1.index
                    );
                });
            }
        }
    }

    #[test]
    fn arrows_follow_an_english_address_inside_arabic() {
        let text = "اكتب إلى ada@example.org غداً";
        let start = text.find("ada@").unwrap();
        let end = start + "ada@example.org".len();
        let (mut fonts, mut editor, mut map) = layout(text, 450., |_| ParagraphStyle {
            direction: Rtl,
            ..Default::default()
        });
        // The Arabic goes on from the end of the address at its left, and from its start at its
        // right.
        editor.set_cursor(Cursor::new_with_affinity(0, start, Affinity::After));
        for index in (start + 1..end).chain([start]) {
            map.navigate(&mut editor, &mut fonts, Motion::Right);
            assert_eq!(editor.cursor().index, index);
        }
        for index in (start + 1..end).rev().chain([end]) {
            map.navigate(&mut editor, &mut fonts, Motion::Left);
            assert_eq!(editor.cursor().index, index);
        }
    }

    #[test]
    fn shift_with_an_arrow_selects_letter_by_letter_in_the_order_of_the_text() {
        let text = "אב ada גד";
        let (mut fonts, mut editor, mut map) = layout(text, 450., |_| ParagraphStyle::default());
        let mut stops: Vec<_> = text.char_indices().map(|(at, _)| at).collect();
        stops.push(text.len());
        for (motion, stops) in [
            (Motion::Left, stops.clone()),
            (Motion::Right, stops.iter().rev().copied().collect()),
            (Motion::LeftWord, vec![0, 4, 8, text.len()]),
            (Motion::RightWord, vec![text.len(), 9, 5, 0]),
        ] {
            let anchor = Cursor::new(0, stops[0]);
            editor.set_cursor(anchor);
            editor.set_selection(Selection::Normal(anchor));
            for stop in &stops[1..] {
                map.navigate(&mut editor, &mut fonts, motion);
                assert_eq!(editor.cursor().index, *stop, "{motion:?}");
            }
        }
    }

    #[test]
    fn an_arrow_comes_by_every_place_of_a_mixed_text_once() {
        let mut texts = vec![String::new()];
        let mut longest = 0..1;
        for _ in 0..4 {
            for index in longest.clone() {
                let text = texts[index].clone();
                texts.extend(['a', '1', ' ', 'א'].map(|letter| format!("{text}{letter}")));
            }
            longest = longest.end..texts.len();
        }
        for (direction, forward, back) in [
            (Ltr, Motion::Right, Motion::Left),
            (Rtl, Motion::Left, Motion::Right),
        ] {
            let (mut fonts, mut editor, mut map) =
                layout(&texts.join("\n"), 320., |_| ParagraphStyle {
                    direction,
                    ..Default::default()
                });
            for (line, text) in texts.iter().enumerate() {
                let mut all: Vec<_> = text.char_indices().map(|(at, _)| (line, at)).collect();
                all.push((line, text.len()));
                let mut way = |edge, motion| -> Vec<_> {
                    editor.set_cursor(Cursor::new(line, 0));
                    map.navigate(&mut editor, &mut fonts, edge);
                    let step = |_| {
                        let cursor = editor.cursor();
                        let x = editor.with_buffer(|buffer| caret(buffer, cursor).unwrap().0);
                        map.navigate(&mut editor, &mut fonts, motion);
                        (x, cursor)
                    };
                    all.iter().map(step).collect()
                };
                let there = way(Motion::Home, forward);
                let mut back = way(Motion::End, back);
                back.reverse();
                assert_eq!(there, back, "{text:?}");
                let goes_on = |from: &(f32, _), to: &(f32, _)| {
                    if direction == Rtl {
                        to.0 < from.0
                    } else {
                        from.0 < to.0
                    }
                };
                assert!(there.is_sorted_by(goes_on), "{text:?} {there:?}");
                let mut places: Vec<_> = there.iter().map(|(_, at)| (at.line, at.index)).collect();
                places.sort_unstable();
                assert_eq!(places, all, "{text:?}");
            }
        }
    }

    #[test]
    fn a_held_arrow_goes_on_from_row_to_row() {
        // In a narrow column rows also end inside words that run against the paragraph.
        for text in [
            "שלום abcdefghijkl 123456 שלום",
            "abאב cd אבגדהוזחטיכל  123456 abאב",
        ] {
            for (direction, forward, back) in [
                (Ltr, Motion::Right, Motion::Left),
                (Rtl, Motion::Left, Motion::Right),
                (Ltr, Motion::RightWord, Motion::LeftWord),
                (Rtl, Motion::LeftWord, Motion::RightWord),
            ] {
                let (mut fonts, mut editor, mut map) = layout(text, 40., |_| ParagraphStyle {
                    direction,
                    ..Default::default()
                });
                for (start, motion, end) in [
                    (Motion::BufferStart, forward, text.len()),
                    (Motion::BufferEnd, back, 0),
                ] {
                    map.navigate(&mut editor, &mut fonts, start);
                    let mut carets = Vec::new();
                    loop {
                        let cursor = editor.cursor();
                        let caret = editor.with_buffer(|buffer| caret(buffer, cursor)).unwrap();
                        if carets.last() == Some(&caret) {
                            break;
                        }
                        assert!(!carets.contains(&caret), "{text:?} {motion:?} {carets:?}");
                        carets.push(caret);
                        map.navigate(&mut editor, &mut fonts, motion);
                    }
                    assert_eq!(editor.cursor().index, end, "{text:?} {motion:?}");
                }
            }
        }
    }

    #[test]
    fn the_caret_stays_in_sight_beside_blanks_that_are_not_drawn() {
        let (_, word, _) = layout("word", 320., |_| ParagraphStyle::default());
        let width = word.with_buffer(|buffer| buffer.layout_runs().next().unwrap().line_w);
        // Next to a word that fills its row there is no room for a blank.
        let text = " word  word  ";
        let (mut fonts, mut editor, mut map) =
            layout(text, width + 1., |_| ParagraphStyle::default());
        editor.with_buffer(|buffer| {
            let drawn: Vec<_> = buffer.layout_runs().map(|run| glyph_range(&run)).collect();
            assert_eq!(drawn, [1..5, 7..11]);
            for at in 0..=text.len() {
                for affinity in [Affinity::Before, Affinity::After] {
                    let cursor = Cursor::new_with_affinity(0, at, affinity);
                    assert!(caret(buffer, cursor).is_some(), "{at} {affinity:?}");
                }
            }
        });
        for (motion, place) in [
            (Motion::BufferStart, 0),
            (Motion::End, 5),
            (Motion::Right, 7),
            (Motion::Left, 5),
            (Motion::BufferEnd, text.len()),
            (Motion::Home, 7),
        ] {
            map.navigate(&mut editor, &mut fonts, motion);
            assert_eq!(editor.cursor().index, place, "{motion:?}");
        }
    }

    #[test]
    fn a_line_has_its_ends_where_another_direction_begins() {
        // Hebrew at the end of an English line, and digits at the start of a Hebrew one.
        for text in ["Hi משה", "12 אב"] {
            let (mut fonts, mut editor, mut map) =
                layout(text, 320., |_| ParagraphStyle::default());
            let (left, right, rtl) = editor.with_buffer(|buffer| {
                let run = buffer.layout_runs().next().unwrap();
                let left = run.glyphs.iter().map(|g| g.x).reduce(f32::min);
                let right = run.glyphs.iter().map(|g| g.x + g.w).reduce(f32::max);
                (left.unwrap(), right.unwrap(), run.rtl)
            });
            let ends = if rtl { [right, left] } else { [left, right] };
            for (place, x, keys) in [
                (0, ends[0], [Motion::Home, Motion::BufferStart]),
                (text.len(), ends[1], [Motion::End, Motion::BufferEnd]),
            ] {
                let is_there = |editor: &Editor<'_>| {
                    let (caret, ..) =
                        editor.with_buffer(|buffer| caret(buffer, editor.cursor()).unwrap());
                    assert_eq!(editor.cursor().index, place, "{text:?}");
                    assert!((caret - x).abs() < 0.01, "{text:?} at {place}");
                };
                for key in keys {
                    editor.set_cursor(Cursor::new(0, "12".len()));
                    map.navigate(&mut editor, &mut fonts, key);
                    is_there(&editor);
                }
                // The width of the text is less than half of the room.
                let beside = if x == left { left - 9. } else { right + 9. };
                let press = Action::Click {
                    x: beside as i32,
                    y: 8,
                };
                map.pointer(&mut editor, &mut fonts, press);
                is_there(&editor);
            }
        }
    }

    #[test]
    fn a_letter_typed_at_the_end_of_a_mixed_line_has_the_caret_beside_it() {
        let text = "Hi משה";
        let (_, mut editor, map) = layout(text, 320., |_| ParagraphStyle::default());
        map.restore(&mut editor, text.len() as i32, text.len() as i32);
        editor.with_buffer(|buffer| {
            let run = buffer.layout_runs().next().unwrap();
            let last = run.glyphs.iter().find(|g| g.end == text.len()).unwrap();
            assert_eq!(caret(buffer, editor.cursor()).unwrap().0, last.x);
        });
    }

    #[test]
    fn arrows_stop_at_the_visible_edge_when_the_whole_run_opposes_the_paragraph() {
        for (text, direction) in [("Ada", Rtl), ("שלום", Ltr)] {
            let (mut fonts, mut editor, mut map) = layout(text, 320., |_| ParagraphStyle {
                direction,
                ..Default::default()
            });
            for (x, arrow, word) in [
                (0, Motion::Left, Motion::LeftWord),
                (320, Motion::Right, Motion::RightWord),
            ] {
                map.pointer(&mut editor, &mut fonts, Action::Click { x, y: 8 });
                let edge = editor.cursor();
                for motion in [arrow, word] {
                    map.navigate(&mut editor, &mut fonts, motion);
                    assert_eq!(editor.cursor(), edge, "{text} {motion:?}");
                }
            }
        }
    }

    #[test]
    fn lam_alef_caret_hit_drag_and_highlight_agree_in_both_base_directions() {
        let text = "لا";
        for direction in [Ltr, Rtl] {
            let (mut fonts, mut editor, mut map) = layout(text, 320., |_| ParagraphStyle {
                direction,
                align: Alignment::Center,
            });
            let lam = "ل".len();
            let (right, middle, left, y) = editor.with_buffer(|buffer| {
                let run = buffer.layout_runs().next().unwrap();
                // Beside the letters, and not at the start of the row.
                let at = |i| Cursor::new_with_affinity(0, i, Affinity::from_after(i == 0));
                let x = |i| caret(buffer, at(i)).unwrap().0;
                let (right, middle, left) = (x(0), x(lam), x(text.len()));
                assert!(left < middle && middle < right);
                let y = run.line_y;
                for (from, to, start, end) in
                    [(0, lam, middle, right), (lam, text.len(), left, middle)]
                {
                    let spans = run.highlight(at(from), at(to)).collect::<Vec<_>>();
                    assert_eq!(spans.len(), 1);
                    assert!((spans[0].0 - start).abs() < 0.01);
                    assert!((spans[0].0 + spans[0].1 - end).abs() < 0.01);
                    assert_eq!(buffer.hit(end * 0.8 + start * 0.2, y).unwrap().index, from);
                    assert_eq!(buffer.hit(start * 0.8 + end * 0.2, y).unwrap().index, to);
                }
                assert_eq!(buffer.hit(0., y).unwrap().index, text.len());
                assert_eq!(buffer.hit(320., y).unwrap().index, 0);
                (right, middle, left, y.round() as i32)
            });
            map.pointer(
                &mut editor,
                &mut fonts,
                Action::Click {
                    x: right.floor() as i32,
                    y,
                },
            );
            map.pointer(
                &mut editor,
                &mut fonts,
                Action::Drag {
                    x: middle.round() as i32,
                    y,
                },
            );
            assert_eq!(editor.copy_selection().as_deref(), Some("ل"));
            map.pointer(
                &mut editor,
                &mut fonts,
                Action::Drag {
                    x: left.ceil() as i32,
                    y,
                },
            );
            assert_eq!(editor.copy_selection().as_deref(), Some(text));
        }
    }

    #[test]
    fn selecting_lam_after_latin_text_skips_the_alef_between_them() {
        let text = "aلا";
        let (_, editor, map) = layout(text, 320., |_| ParagraphStyle::default());
        editor.with_buffer(|buffer| {
            let selected = 0.."aل".len();
            let spans = map.squiggles(buffer, std::slice::from_ref(&selected));
            assert_eq!(spans.len(), 2);
            assert!(spans[0].right < spans[1].left);
            let middle = caret(buffer, map.cursor(selected.end as i32)).unwrap().0;
            assert!((spans[1].left - middle).abs() < 0.01);
        });
    }

    #[test]
    fn motion_and_drag_never_split_marks_or_an_emoji_sequence() {
        use unicode_segmentation::UnicodeSegmentation;
        let text = "بِّلا👩🏽‍💻شَ";
        let (mut fonts, mut editor, mut map) = layout(text, 360., |_| ParagraphStyle {
            direction: Rtl,
            ..Default::default()
        });
        let mut stops = text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        stops.push(text.len());
        for &stop in &stops[1..] {
            map.navigate(&mut editor, &mut fonts, Motion::Left);
            assert_eq!(editor.cursor().index, stop);
        }
        for &stop in stops[..stops.len() - 1].iter().rev() {
            map.navigate(&mut editor, &mut fonts, Motion::Right);
            assert_eq!(editor.cursor().index, stop);
        }
        map.pointer(&mut editor, &mut fonts, Action::Click { x: 360, y: 8 });
        for x in (0..360).rev() {
            map.pointer(&mut editor, &mut fonts, Action::Drag { x, y: 8 });
            let offset = map.document_offset(editor.cursor()) as usize;
            assert!(stops.contains(&offset), "byte {offset} for x={x}");
        }
        assert_eq!(editor.copy_selection().as_deref(), Some(text));
    }

    #[test]
    fn vertical_motion_retains_a_physical_column_across_alignment_and_direction_changes() {
        let text = "example\n\nمثال\nexample";
        let (mut fonts, mut editor, mut map) = layout(text, 360., |_| ParagraphStyle::default());
        editor.set_cursor(Cursor::new(0, 3));
        for (line, byte) in [(1, 0), (2, "مثال".len()), (3, 3)] {
            map.navigate(&mut editor, &mut fonts, Motion::Down);
            assert_eq!((editor.cursor().line, editor.cursor().index), (line, byte));
        }
        for _ in 0..3 {
            map.navigate(&mut editor, &mut fonts, Motion::Up);
        }
        assert_eq!((editor.cursor().line, editor.cursor().index), (0, 3));
    }

    #[test]
    fn word_motion_follows_the_local_run_and_home_and_end_stay_on_the_wrapped_row() {
        let text = "שלום English text موعد";
        let (mut fonts, mut editor, mut map) = layout(text, 360., |_| ParagraphStyle::default());
        let start = text.find("English").unwrap();
        editor.set_cursor(Cursor::new_with_affinity(0, start, Affinity::After));
        let caret_x = |editor: &Editor<'_>| {
            editor.with_buffer(|buffer| caret(buffer, editor.cursor()).unwrap().0)
        };
        let left = caret_x(&editor);
        map.navigate(&mut editor, &mut fonts, Motion::RightWord);
        assert_eq!(editor.cursor().index, start + "English".len());
        map.navigate(&mut editor, &mut fonts, Motion::LeftWord);
        assert_eq!(caret_x(&editor), left);
        let (mut fonts, mut editor, mut map) = layout(
            "مرحبا بكم في عالم البريد الإلكتروني",
            64.,
            |_| ParagraphStyle::default(),
        );
        let (start, end, top) = editor.with_buffer(|buffer| {
            let second = buffer.layout_runs().nth(1).unwrap();
            (
                second.glyphs.iter().map(|g| g.start).min().unwrap(),
                second.glyphs.iter().map(|g| g.end).max().unwrap(),
                second.line_top,
            )
        });
        editor.set_cursor(Cursor::new_with_affinity(0, start, Affinity::After));
        for (motion, byte) in [(Motion::End, end), (Motion::Home, start)] {
            map.navigate(&mut editor, &mut fonts, motion);
            assert_eq!(editor.cursor().index, byte);
            editor.with_buffer(|buffer| assert_eq!(caret(buffer, editor.cursor()).unwrap().1, top));
        }
    }

    #[test]
    fn spell_underlines_leave_gaps_between_visual_runs_and_hide_during_preedit() {
        let text = "שלום abc";
        let (_, editor, mut map) = layout(text, 360., |_| ParagraphStyle::default());
        let end = text.find('b').unwrap();
        editor.with_buffer(|buffer| {
            let word = 0..end;
            let ranges = std::slice::from_ref(&word);
            let spans = map.squiggles(buffer, ranges);
            assert_eq!(spans.len(), 2);
            let run = buffer.layout_runs().next().unwrap();
            for glyph in run.glyphs {
                let x = glyph.x + glyph.w / 2.;
                assert_eq!(
                    spans.iter().any(|s| s.left <= x && x <= s.right),
                    glyph.start < end
                );
            }
            map.preedit = 0.."ש".len();
            assert!(map.squiggles(buffer, ranges).is_empty());
        });
    }

    #[test]
    fn wrapping_distinguishes_both_sides_of_the_same_byte_and_keeps_a_real_empty_line() {
        for (word, direction) in [
            ("abcdefghijklmnopqrstuvwxyz", Ltr),
            ("אבגדהוזחטיכלמנסעפצקרשת", Rtl),
        ] {
            let text = format!("{word}\n");
            let (_, mut editor, map) = layout(&text, 64., |at| ParagraphStyle {
                direction: if at == 0 { direction } else { Rtl },
                ..Default::default()
            });
            editor.with_buffer(|buffer| {
                let runs: Vec<_> = buffer.layout_runs().collect();
                assert!(runs.len() > 2);
                let split = runs[1].glyphs.iter().map(|g| g.start).min().unwrap();
                let before = caret(
                    buffer,
                    Cursor::new_with_affinity(0, split, Affinity::Before),
                )
                .unwrap();
                let after =
                    caret(buffer, Cursor::new_with_affinity(0, split, Affinity::After)).unwrap();
                assert!(before.1 < after.1);
                assert_eq!(before.0 > after.0, direction == Ltr);
                assert!(runs.last().unwrap().rtl);
                let last = Cursor::new(1, 0);
                let (x, y, h) = caret(buffer, last).unwrap();
                assert_eq!(x, 64.);
                assert_eq!(buffer.hit(x - 1., y + h / 2.).unwrap().index, 0);
                assert_eq!(map.document_offset(last), text.len() as i32);
                assert_eq!(buffer.lines[1].text(), "");
            });
            map.restore(&mut editor, 0, text.len() as i32);
            assert_eq!(editor.copy_selection().as_deref(), Some(text.as_str()));
        }
    }

    #[test]
    fn typing_reshapes_only_the_edited_paragraph() {
        let mut font_system = FontSystem::new();
        let attrs = Attrs::new().family(cosmic_text::Family::Name(UI_FONT_FAMILY));
        let mut buffer = Buffer::new(&mut font_system, Metrics::new(13.0, 18.0));
        buffer.set_size(Some(600.0), None);
        let text = (0..200)
            .map(|line| format!("> quoted line {line}\n"))
            .collect::<String>();
        let mut apply = |buffer: &mut Buffer, text: &str| {
            let replaced = replace_changed_lines(
                buffer,
                Paragraphs::default().lines(
                    &[(text, attrs.clone())],
                    &attrs,
                    0..0,
                    |_| ParagraphStyle::default(),
                    |_| false,
                ),
            );
            let reshaped = buffer
                .lines
                .iter()
                .filter(|line| line.shape_opt().is_none())
                .count();
            for line in replaced.clone() {
                buffer.line_layout(&mut font_system, line);
            }
            buffer.shape_until_scroll(&mut font_system, false);
            assert!(buffer.lines.iter().all(|line| line.shape_opt().is_some()));
            (replaced, reshaped)
        };

        let (_, reshaped) = apply(&mut buffer, &text);
        assert_eq!(reshaped, 201); // 200 quoted lines and the final empty paragraph.
        let typed = text.replacen("quoted line 100", "quoted line 100!", 1);
        assert_eq!(apply(&mut buffer, &typed), (100..101, 1));
        let split = typed.replacen("quoted line 50", "quoted\nline 50", 1);
        assert_eq!(apply(&mut buffer, &split), (50..52, 2));
        assert_eq!(buffer.lines.len(), 202);
        assert_eq!(apply(&mut buffer, &typed), (50..51, 1));
        assert_eq!(apply(&mut buffer, &typed), (201..201, 0));
        assert_eq!(buffer.lines.len(), 201);
    }

    #[test]
    fn editing_the_first_strong_character_reshapes_only_its_auto_paragraph() {
        let original = "One\n123 Ada موعد\nThree";
        let (mut fonts, mut editor, mut map) =
            layout(original, 400., |_| ParagraphStyle::default());
        let base = Attrs::new();
        editor.with_buffer_mut(|buffer| {
            assert!(!buffer.lines[1].shape_opt().unwrap().rtl);
            for (text, rtl) in [("One\n123 موعد\nThree", true), (original, false)] {
                let lines = map.lines(
                    &[(text, base.clone())],
                    &base,
                    0..0,
                    |_| ParagraphStyle::default(),
                    |_| false,
                );
                assert_eq!(replace_changed_lines(buffer, lines), 1..2);
                assert!(
                    buffer.lines[0].shape_opt().is_some() && buffer.lines[2].shape_opt().is_some()
                );
                buffer.line_layout(&mut fonts, 1);
                let line = &buffer.lines[1];
                assert_eq!(line.direction(), Direction::Auto);
                assert_eq!(line.align(), None);
                assert_eq!(line.shape_opt().unwrap().rtl, rtl);
            }
        });
    }

    #[test]
    fn an_empty_rtl_paragraph_can_have_auto_or_physical_alignment() {
        let (_, editor, _) = layout("\n\n\n", 400., |at| ParagraphStyle {
            direction: Rtl,
            align: [
                Alignment::Auto,
                Alignment::Left,
                Alignment::Center,
                Alignment::Right,
            ][at],
        });
        editor.with_buffer(|buffer| {
            for (index, x) in [400., 0., 200., 400.].into_iter().enumerate() {
                assert!(buffer.lines[index].shape_opt().unwrap().rtl);
                assert_eq!(caret(buffer, Cursor::new(index, 0)).unwrap().0, x);
            }
        });
    }

    #[test]
    fn direction_only_edits_invalidate_one_paragraph_and_reset_on_reuse() {
        let text = format!("{SAMPLE}\n{SAMPLE}\n{SAMPLE}");
        let (mut fonts, mut editor, mut map) = layout(&text, 400., |_| ParagraphStyle::default());
        let base = Attrs::new();
        let second_rtl = |at| ParagraphStyle {
            direction: if at == SAMPLE.len() + 1 { Rtl } else { Auto },
            ..Default::default()
        };
        let lines = map.lines(&[(&text, base.clone())], &base, 0..0, second_rtl, |_| false);
        editor.with_buffer_mut(|buffer| {
            assert_eq!(replace_changed_lines(buffer, lines), 1..2);
            assert!(buffer.lines[0].shape_opt().is_some() && buffer.lines[2].shape_opt().is_some());
            buffer.line_layout(&mut fonts, 1);
            let line = &mut buffer.lines[1];
            assert!(line.shape_opt().unwrap().rtl);
            assert!(!line.set_direction(Direction::RightToLeft));
            assert!(line.layout_opt().is_some());
            assert!(line.set_direction(Direction::LeftToRight));
            assert!(line.layout_opt().is_none() && line.shape_opt().is_none());
            assert!(!line.shape(&mut fonts, 4).rtl);
            let mut tail = line.split_off(3);
            assert_eq!(tail.direction(), Direction::LeftToRight);
            tail.reset_new(
                "مرحبا",
                LineEnding::default(),
                AttrsList::new(&base),
                Shaping::Advanced,
            );
            assert_eq!(tail.direction(), Direction::Auto);
            assert!(tail.shape(&mut fonts, 4).rtl);
        });
    }

    #[test]
    fn offset_and_preedit_round_trip_on_both_sides_of_each_break() {
        let base = Attrs::new();
        let bold = base.clone().weight(Weight::BOLD);
        let mut map = Paragraphs::default();
        for boundary in ["\r\n", "\u{2029}", "\n", "\r", "\u{85}"] {
            for first in ["Ada", "موعد", "héllo"] {
                let after = first.len() + boundary.len();
                let text = format!("{first}{boundary}世界");
                for at in [0, first.len(), after, text.len()] {
                    for preedit in ["", "אב", "👩‍💻"] {
                        let spans = [
                            (&text[..at], base.clone()),
                            (preedit, bold.clone()),
                            (&text[at..], base.clone()),
                        ];
                        let lines = map.lines(
                            &spans,
                            &base,
                            at..at + preedit.len(),
                            |_| ParagraphStyle::default(),
                            |_| false,
                        );
                        assert_eq!(lines.len(), 2);
                        let caret = map.cursor((at + preedit.len()) as i32);
                        assert_eq!(caret.line, usize::from(at >= after));
                        assert_eq!(map.document_offset(caret), at as i32);
                        for (byte, _) in text.char_indices().chain([(text.len(), '\0')]) {
                            let visual = byte + if byte > at { preedit.len() } else { 0 };
                            let cursor = map.cursor(visual as i32);
                            let expected = if boundary == "\r\n" && byte == first.len() + 1 {
                                byte - 1
                            } else {
                                byte
                            };
                            assert_eq!(map.document_offset(cursor), expected as i32);
                        }
                    }
                }
            }
        }
        let lines = map.lines(
            &[("a\r", base.clone()), ("\nb\u{2029}", bold.clone())],
            &base,
            0..0,
            |_| ParagraphStyle::default(),
            |_| false,
        );
        assert_eq!(
            lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            ["a", "b", ""]
        );
        assert_eq!(lines[1].attrs.get_span(0).weight, Weight::BOLD);
    }
}
