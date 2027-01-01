// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! The cursor in a paragraph with letters from right to left.
//!
//! Where these meet other letters in a line, the gap between the two is beside two places in the
//! text, and each of the places is beside a second gap. An arrow key would go back and forth between
//! them. So every gap has one place here and every place one gap. The first and the last gap have
//! the start and the end of the line. Where two directions meet, one text is set into the other, and
//! the gap has the place in the outer one. Android moves the cursor like this too.

use super::layout::Layout;
use super::shaping::{Brush, TextParagraph};
use super::*;
use crate::items::{
    TextCursorAffinity, TextCursorDirection, next_word_boundary, prev_word_boundary,
};
use alloc::vec;
use parley::layout::{BreakReason, Cluster};
use unicode_segmentation::GraphemeCursor;

/// A place in the text, and the side of it the cursor shows on.
type TextCursor = (usize, TextCursorAffinity);

struct Letter<'a> {
    cluster: Cluster<'a, Brush>,
    /// Counts from the start of the whole text, as every place here.
    range: Range<usize>,
}

/// A line of a paragraph. Its gaps count from the left, from 0 up to the number of its letters.
pub(super) struct BidiLine<'a> {
    line: parley::Line<'a, Brush>,
    /// From the left, without a line break.
    letters: Vec<Letter<'a>>,
    /// The place that each gap has.
    places: Vec<usize>,
    start: usize,
    end: usize,
}

impl<'a> BidiLine<'a> {
    pub(super) fn new(line: parley::Line<'a, Brush>, paragraph: &TextParagraph) -> Self {
        let in_text = |range: Range<usize>| {
            paragraph.range.start + range.start..paragraph.range.start + range.end
        };
        let mut range = in_text(line.text_range());
        let mut letters: Vec<_> = line
            .runs()
            .flat_map(|run| run.visual_clusters())
            .map(|cluster| Letter { cluster, range: in_text(cluster.text_range()) })
            .collect();
        if let Some(index) = letters.iter().position(|letter| letter.cluster.is_hard_line_break()) {
            range.end = letters.remove(index).range.start;
        }
        let (start, end) =
            if paragraph.goes_left { (letters.len(), 0) } else { (0, letters.len()) };
        let places = vec![range.start; letters.len() + 1];
        let mut line = Self { line, letters, places, start, end };
        line.places[end] = range.end;

        let mut in_order: Vec<_> = (0..line.letters.len()).collect();
        in_order.sort_unstable_by_key(|index| line.letters[*index].range.start);
        for &[before, after] in in_order.array_windows() {
            let place = line.letters[after].range.start;
            // The text after the place is set into the one before it, if it begins where that goes on
            let gap = line.gap_beside(before, true);
            let beyond = if line.letters[before].cluster.is_rtl() {
                line.letters[..gap].last()
            } else {
                line.letters[gap..].first()
            };
            let is_there = (before < after) != line.letters[before].cluster.is_rtl();
            let is_set_in = is_there && beyond.is_some_and(|letter| letter.range.start >= place);
            let gap = if is_set_in { gap } else { line.gap_beside(after, false) };
            line.places[gap] = place;
        }
        line
    }

    /// The gap at the end of a letter, or at its start.
    fn gap_beside(&self, letter: usize, at_its_end: bool) -> usize {
        letter + usize::from(self.letters[letter].cluster.is_rtl() != at_its_end)
    }

    /// The next gap on that side.
    fn next_gap(&self, gap: usize, left: bool) -> Option<usize> {
        if left { gap.checked_sub(1) } else { (gap < self.letters.len()).then_some(gap + 1) }
    }

    /// The gap a cursor shows in.
    pub(super) fn gap(&self, (place, affinity): TextCursor) -> usize {
        let find = |is_there: &dyn Fn(&Range<usize>) -> bool, at_its_end| {
            let letter = self.letters.iter().position(|letter| is_there(&letter.range))?;
            Some(self.gap_beside(letter, at_its_end))
        };
        let before = find(&|range| range.start < place && place <= range.end, true);
        let after = find(&|range| range.contains(&place), false);
        match affinity {
            TextCursorAffinity::LineStart if before.is_none() => Some(self.start),
            TextCursorAffinity::LineEnd if after.is_none() => Some(self.end),
            TextCursorAffinity::NextCharacter | TextCursorAffinity::LineStart => after.or(before),
            TextCursorAffinity::PreviousCharacter | TextCursorAffinity::LineEnd => before.or(after),
        }
        .unwrap_or_default()
    }

    /// The cursor at the place that a gap has.
    pub(super) fn cursor(&self, gap: usize) -> TextCursor {
        let place = self.places[gap];
        let affinities = if gap == self.end {
            [TextCursorAffinity::PreviousCharacter, TextCursorAffinity::LineEnd]
        } else if gap == self.start {
            [TextCursorAffinity::NextCharacter, TextCursorAffinity::LineStart]
        } else {
            [TextCursorAffinity::NextCharacter, TextCursorAffinity::PreviousCharacter]
        };
        let [usual, other] = affinities.map(|affinity| (place, affinity));
        if self.gap(usual) == gap { usual } else { other }
    }

    /// How far a gap is from the left edge of the paragraph.
    pub(super) fn x(&self, gap: usize) -> f32 {
        let left = |letter: &Letter<'_>| letter.cluster.visual_offset().unwrap_or_default();
        match self.letters[..gap].last() {
            Some(letter) => left(letter) + letter.cluster.advance(),
            None => self.letters.first().map_or(self.line.metrics().offset, left),
        }
    }

    /// From the top to the bottom of a cursor, in the paragraph.
    pub(super) fn y(&self) -> Range<f32> {
        let metrics = self.line.metrics();
        metrics.block_min_coord.min(metrics.content_block_min_coord)
            ..metrics.block_max_coord.max(metrics.content_block_max_coord)
    }

    /// The gap at the end of the line that `x` is beyond, if it is.
    pub(super) fn gap_beyond(&self, x: f32) -> Option<usize> {
        let last = self.letters.len();
        if x < self.x(0) { Some(0) } else { (x > self.x(last)).then_some(last) }
    }
}

impl TextParagraph {
    /// Whether letters from right to left are in it, or decide which way it goes.
    pub(super) fn is_bidi(&self) -> bool {
        self.goes_left || self.layout.lines().any(|line| line.runs().any(|run| run.is_rtl()))
    }

    /// The line the cursor shows in and its number, if the paragraph has letters from right to left.
    pub(super) fn bidi_line(&self, (place, affinity): TextCursor) -> Option<(usize, BidiLine<'_>)> {
        if self.range.is_empty() || !self.is_bidi() {
            return None;
        }
        let place = place - self.range.start;
        let is_before = affinity.is_before();
        let number = self.layout.lines().position(|line| {
            let end = line.text_range().end;
            // After a line break the cursor is on the next line
            place < end || is_before && place == end && line.break_reason() != BreakReason::Explicit
        });
        let number = number.unwrap_or(self.layout.len() - 1);
        Some((number, BidiLine::new(self.layout.get(number)?, self)))
    }
}

impl Layout {
    /// The paragraph with that place in the text.
    fn paragraph_at(&self, place: usize) -> Option<usize> {
        self.paragraphs.iter().rposition(|paragraph| paragraph.range.start <= place)
    }

    /// The cursor in the gap that has that place in the text.
    fn cursor_at(&self, place: usize) -> TextCursor {
        let cursor = (place, TextCursorAffinity::NextCharacter);
        let paragraph = self.paragraph_at(place).map(|index| &self.paragraphs[index]);
        let line = paragraph.and_then(|paragraph| paragraph.bidi_line(cursor));
        let gap = line.and_then(|(_, line)| {
            let gap = line.places.iter().position(|other| *other == place)?;
            Some(line.cursor(gap))
        });
        gap.unwrap_or(cursor)
    }

    /// The side of `place` the cursor shows on once the text in front of it has changed, if letters
    /// from right to left are in the paragraph. It stays beside the letter that was typed, which is
    /// where the next one goes.
    pub(super) fn side_after_change(&self, place: usize) -> Option<TextCursorAffinity> {
        let paragraph = &self.paragraphs[self.paragraph_at(place)?];
        let (_, line) = paragraph.bidi_line((place, TextCursorAffinity::NextCharacter))?;
        let follows_a_letter = line.letters.iter().any(|letter| letter.range.start < place);
        Some(if follows_a_letter {
            TextCursorAffinity::PreviousCharacter
        } else {
            line.cursor(line.start).1
        })
    }

    /// The cursor in the gap that is next on that side.
    fn cursor_beside(&self, cursor: TextCursor, left: bool) -> Option<TextCursor> {
        let index = self.paragraph_at(cursor.0)?;
        let paragraph = &self.paragraphs[index];
        let forward = left == paragraph.goes_left;
        if let Some((number, line)) = paragraph.bidi_line(cursor) {
            let gap = line.gap(cursor);
            if let Some(next) = line.next_gap(gap, left) {
                return Some(line.cursor(next));
            }
            let next = if forward { Some(number + 1) } else { number.checked_sub(1) };
            if let Some(next) = next.and_then(|number| paragraph.layout.get(number)) {
                let next = BidiLine::new(next, paragraph);
                let first = if left { next.letters.len() } else { 0 };
                // The end of a wrapped line and the start of the next one are the same place
                let is_same = next.places[first] == line.places[gap];
                let second = next.next_gap(first, left).filter(|_| is_same);
                return Some(next.cursor(second.unwrap_or(first)));
            }
        }
        let place = if forward {
            self.paragraphs.get(index + 1)?.range.start
        } else {
            self.paragraphs[index.checked_sub(1)?].range.end
        };
        Some(self.cursor_at(place))
    }

    /// The cursor at the end of the selection that shows on that side.
    fn cursor_beside_selection(&self, selection: Range<usize>, left: bool) -> Option<TextCursor> {
        // Each end shows beside the letter that is selected there
        let ends = [
            (selection.start, TextCursorAffinity::NextCharacter),
            (selection.end, TextCursorAffinity::PreviousCharacter),
        ];
        let start = self.paragraph_at(selection.start)?;
        let shown = ends.map(|end| {
            let index = self.paragraph_at(end.0)?;
            let (number, line) = self.paragraphs[index].bidi_line(end)?;
            let gap = line.gap(end);
            Some(((index, number), gap, line.cursor(gap)))
        });
        let starts_on_the_left = match &shown {
            [Some((line, first, _)), Some((other, last, _))] if line == other => first <= last,
            _ => !self.paragraphs[start].goes_left,
        };
        let end = usize::from(left != starts_on_the_left);
        let [first, last] = shown;
        let shown = if end == 0 { first } else { last };
        Some(shown.map_or_else(|| self.cursor_at(ends[end].0), |(.., cursor)| cursor))
    }

    /// See [`super::text_input_cursor_after_key`].
    pub(super) fn cursor_after_key(
        &self,
        text: &str,
        cursor: TextCursor,
        selection: Range<usize>,
        direction: &TextCursorDirection,
        extends: bool,
        next: TextCursor,
    ) -> TextCursor {
        let Some(paragraph) = self.paragraph_at(cursor.0).map(|index| &self.paragraphs[index])
        else {
            return next;
        };
        match direction {
            TextCursorDirection::Left | TextCursorDirection::Right if paragraph.is_bidi() => {
                let left = matches!(direction, TextCursorDirection::Left);
                let next = if extends {
                    // By sight the letters that are selected would jump about
                    let mut letters = GraphemeCursor::new(cursor.0, text.len(), true);
                    let place = if left == paragraph.goes_left {
                        letters.next_boundary(text, 0)
                    } else {
                        letters.prev_boundary(text, 0)
                    };
                    place.ok().flatten().map(|place| self.cursor_at(place))
                } else if selection.is_empty() {
                    self.cursor_beside(cursor, left)
                } else {
                    self.cursor_beside_selection(selection, left)
                };
                next.unwrap_or(cursor)
            }
            TextCursorDirection::LeftByWord if paragraph.goes_left => {
                self.cursor_at(next_word_boundary(text, cursor.0 + 1))
            }
            TextCursorDirection::RightByWord if paragraph.goes_left => {
                self.cursor_at(prev_word_boundary(text, cursor.0.saturating_sub(1)))
            }
            TextCursorDirection::StartOfLine
            | TextCursorDirection::EndOfLine
            | TextCursorDirection::LeftEndOfLine
            | TextCursorDirection::RightEndOfLine => {
                paragraph.bidi_line(cursor).map_or(next, |(_, line)| {
                    line.cursor(match direction {
                        TextCursorDirection::StartOfLine => line.start,
                        TextCursorDirection::EndOfLine => line.end,
                        TextCursorDirection::LeftEndOfLine => 0,
                        _ => line.letters.len(),
                    })
                })
            }
            // These go to what shows on another line
            TextCursorDirection::NextLine
            | TextCursorDirection::PreviousLine
            | TextCursorDirection::PageUp
            | TextCursorDirection::PageDown => next,
            // The others go on in the order of the text
            _ => self.cursor_at(next.0),
        }
    }
}
