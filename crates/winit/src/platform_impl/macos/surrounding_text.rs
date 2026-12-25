//! The focused text input's text as an input method sees it. AppKit counts UTF-16 code units from
//! the start of the text, and marked text sits at the cursor.

use std::ops::Range;

/// The text without marked text, its cursor and its selection.
#[derive(Debug, Default)]
pub struct SurroundingText {
    text: String,
    length_utf16: usize,
    /// The selection in bytes.
    selection: Range<usize>,
    selection_utf16: Range<usize>,
    cursor: usize,
    cursor_utf16: usize,
}

impl SurroundingText {
    /// `cursor` and `anchor` are byte offsets, and `None` comes back for one off the text's
    /// characters.
    pub fn new(text: String, cursor: usize, anchor: usize) -> Option<Self> {
        if !text.is_char_boundary(cursor) || !text.is_char_boundary(anchor) {
            return None;
        }
        let selection = cursor.min(anchor)..cursor.max(anchor);
        let start = utf16_len(&text[..selection.start]);
        let end = start + utf16_len(&text[selection.clone()]);
        let length_utf16 = end + utf16_len(&text[selection.end..]);
        let selection_utf16 = start..end;
        let cursor_utf16 = if cursor == selection.start {
            start
        } else {
            end
        };
        Some(Self {
            text,
            length_utf16,
            selection,
            selection_utf16,
            cursor,
            cursor_utf16,
        })
    }

    /// The cursor, with `held` typed in place of the selection.
    pub fn cursor(&self, held: &str) -> usize {
        if held.is_empty() {
            self.cursor_utf16
        } else {
            self.selection_utf16.start + utf16_len(held)
        }
    }

    /// The selection, or the cursor after `held` typed in its place.
    pub fn selection(&self, held: &str) -> Range<usize> {
        if held.is_empty() {
            self.selection_utf16.clone()
        } else {
            self.cursor(held)..self.cursor(held)
        }
    }

    /// The part of `range` that is in the text, with `held` typed in place of the selection and
    /// `marked` at the cursor, and the range that part has. A range that cuts a character gets all
    /// of it, and one that starts outside the text gets nothing.
    pub fn substring(
        &self,
        range: Range<usize>,
        held: &str,
        marked: &str,
    ) -> Option<(String, Range<usize>)> {
        let (gap, gap_utf16) = if held.is_empty() {
            (
                self.cursor..self.cursor,
                self.cursor_utf16..self.cursor_utf16,
            )
        } else {
            (self.selection.clone(), self.selection_utf16.clone())
        };
        let parts = [
            (&self.text[..gap.start], gap_utf16.start),
            (held, utf16_len(held)),
            (marked, utf16_len(marked)),
            (&self.text[gap.end..], self.length_utf16 - gap_utf16.end),
        ];
        let mut substring = String::new();
        let mut start = None;
        let mut offset = 0;
        for (part, length) in parts {
            let from = range.start.saturating_sub(offset);
            let to = range.end.saturating_sub(offset).min(length);
            if from < to {
                let (skipped, cut) = byte_offset(part, from);
                start.get_or_insert(range.start.max(offset) - cut);
                let part = &part[skipped..];
                let end = end_byte_offset(part, to - from + cut);
                substring.push_str(&part[..end]);
            }
            offset += length;
        }
        let start = start.unwrap_or(range.start);
        let end = start + utf16_len(&substring);
        (range.start < offset).then_some((substring, start..end))
    }

    /// The bytes before and after the selection that `range` covers, in the text with marked text
    /// of `marked_length`. `None` if the range is apart from the selection.
    pub fn around_selection(
        &self,
        range: Range<usize>,
        marked_length: usize,
    ) -> Option<(usize, usize)> {
        let unmarked = |offset: usize| {
            if offset > self.cursor_utf16 {
                self.cursor_utf16.max(offset.saturating_sub(marked_length))
            } else {
                offset
            }
        };
        let (start, _) = byte_offset(&self.text, unmarked(range.start));
        let end = if range.is_empty() {
            start
        } else {
            end_byte_offset(&self.text, unmarked(range.end))
        };
        (start <= self.selection.end && end >= self.selection.start).then(|| {
            (
                self.selection.start.saturating_sub(start),
                end.saturating_sub(self.selection.end),
            )
        })
    }
}

/// The byte offset for the end of a range, behind a character that the UTF-16 offset cuts.
fn end_byte_offset(text: &str, utf16_offset: usize) -> usize {
    let (offset, cut) = byte_offset(text, utf16_offset);
    if cut == 0 {
        return offset;
    }
    offset + text[offset..].chars().next().map_or(0, char::len_utf8)
}

fn utf16_len(text: &str) -> usize {
    text.as_bytes().chunks(BLOCK).map(utf16_len_of_block).sum()
}

/// The sum for a block fits in a byte, which lets the compiler count many bytes at once. An input
/// method asks several times for each key, and the text can be long.
const BLOCK: usize = 127;

/// Counts a character at its first byte. One of four bytes takes two code units.
fn utf16_len_of_block(block: &[u8]) -> usize {
    let units = |&byte: &u8| u8::from(byte & 0xc0 != 0x80) + u8::from(byte >= 0xf0);
    usize::from(block.iter().map(units).sum::<u8>())
}

/// The byte offset of the character at a UTF-16 offset, or the end of the text, and how many code
/// units into that character the offset is.
fn byte_offset(text: &str, utf16_offset: usize) -> (usize, usize) {
    let mut left = utf16_offset;
    let mut offset = 0;
    for block in text.as_bytes().chunks(BLOCK) {
        let units = utf16_len_of_block(block);
        if units > left {
            break;
        }
        left -= units;
        offset += block.len();
    }
    // The last block can end in the middle of a character that it counted.
    while !text.is_char_boundary(offset) {
        offset += 1;
    }
    for c in text[offset..].chars() {
        if c.len_utf16() > left {
            return (offset, left);
        }
        left -= c.len_utf16();
        offset += c.len_utf8();
    }
    (offset, 0)
}
