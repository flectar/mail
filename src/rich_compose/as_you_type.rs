//! What typed characters turn into while a message is written. Each change is an edit of its
//! own after the typed one, so undo brings back exactly what was typed.

use super::{BlockKind, ComposeSelection, Followed, RichComposeDocument, Snapshot};
use super::{block_prefix_text, indent_of, paragraph, to_i32};
use std::ops::Range;

/// The characters that can be part of a mark.
const MARKS: &str = "-*1)";
/// How many of them are remembered at once.
const MAX_MARKS: usize = 256;

/// Where marks were typed in the line being written, in order, as of `revision`. Only these
/// count: not those of pasted or loaded text, nor those an undo brought back.
#[derive(Default)]
pub(super) struct TypedMarks {
    at: Vec<usize>,
    revision: u64,
}

/// A change made while typing, for Backspace right after it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Automatic {
    revision: u64,
    caret: i32,
}

/// The character typed last.
#[derive(Clone, Copy)]
struct Typed {
    character: char,
    start: usize,
    end: usize,
}

impl RichComposeDocument {
    /// [`Self::synchronize_key_edit`] for text the person typed, also through an input method
    /// or an on-screen keyboard. A paste goes there directly.
    pub(crate) fn type_text(
        &mut self,
        new_text: &str,
        anchor: i32,
        cursor: i32,
        key_text: &str,
    ) -> ComposeSelection {
        // An on-screen keyboard's Backspace comes as the text without the character.
        if anchor == cursor
            && self.deletes_before_caret(new_text, cursor)
            && let Some(selection) = self.take_back_automatic()
        {
            return selection;
        }
        let revision = self.revision;
        let selection = self.synchronize_key_edit(new_text, anchor, cursor, key_text);
        let Some(typed) = self.typed_since(revision) else {
            return selection;
        };
        self.remember_mark(typed);
        if self.change_typed(typed) {
            self.automatic = Some(Automatic {
                revision: self.revision,
                caret: self.selection.1,
            });
        }
        self.selection()
    }

    /// Undoes the change that typing just made, when nothing happened since.
    pub(super) fn take_back_automatic(&mut self) -> Option<ComposeSelection> {
        let automatic = self.automatic.take()?;
        (automatic.revision == self.revision
            && self.selection == (automatic.caret, automatic.caret))
            .then(|| self.history("undo"))
            .flatten()
    }

    /// Moving the cursor away leaves the change as it is.
    pub(super) fn keep_automatic_at(&mut self, selection: (i32, i32)) {
        self.automatic = self
            .automatic
            .filter(|automatic| selection == (automatic.caret, automatic.caret));
    }

    fn deletes_before_caret(&self, new_text: &str, cursor: i32) -> bool {
        if self.automatic.is_none() || new_text.len() >= self.text.len() {
            return false;
        }
        let caret = paragraph::valid_offset(&self.text, self.selection.1);
        let range = paragraph::deletion(&self.text, caret..caret, true);
        to_i32(range.start) == cursor
            && new_text.get(..range.start) == Some(&self.text[..range.start])
            && new_text.get(range.start..) == Some(&self.text[range.end..])
    }

    /// The character typed by the edit after `revision`: one alone, or one behind the word
    /// that a keyboard hands over with it. Longer pieces are from its clipboard or spoken.
    fn typed_since(&self, revision: u64) -> Option<Typed> {
        if self.revision == revision {
            return None;
        }
        let change = self.text_changes.back()?;
        if change.revision != self.revision
            || self.selection != (to_i32(change.new_end), to_i32(change.new_end))
        {
            return None;
        }
        let inserted = &self.text[change.start..change.new_end];
        let character = inserted.chars().next_back()?;
        let start = change.new_end - character.len_utf8();
        self.text[change.start..start]
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '\'' | '’'))
            .then_some(Typed {
                character,
                start,
                end: change.new_end,
            })
    }

    fn remember_mark(&mut self, typed: Typed) {
        let line = paragraph::start(&self.text, typed.start);
        let since = std::mem::replace(&mut self.typed_marks.revision, self.revision);
        let mut marks = std::mem::take(&mut self.typed_marks.at);
        marks.retain_mut(|at| match self.follow(since, *at..*at + 1) {
            Followed::Kept(range) | Followed::Bordered(range) => {
                *at = range.start;
                range.start >= line
                    && !(range.start > typed.end
                        && self.text[typed.end..range.start].contains('\n'))
            }
            Followed::Lost => false,
        });
        if MARKS.contains(typed.character) {
            let place = marks.partition_point(|at| *at < typed.start);
            marks.insert(place, typed.start);
        }
        if marks.len() > MAX_MARKS {
            marks.remove(0);
        }
        self.typed_marks.at = marks;
    }

    /// Whether each character of `range` that can be part of a mark was typed.
    fn was_typed(&self, range: Range<usize>) -> bool {
        self.text[range.clone()]
            .char_indices()
            .filter(|(_, character)| MARKS.contains(*character))
            .all(|(at, _)| {
                self.typed_marks
                    .at
                    .binary_search(&(range.start + at))
                    .is_ok()
            })
    }

    /// Changes what `typed` finishes, if anything.
    fn change_typed(&mut self, typed: Typed) -> bool {
        typed.character == ' ' && self.start_block(typed)
    }

    /// `- `, `* ` and `1) ` at the start of a paragraph start a list. `1. ` is an item's
    /// marker itself.
    fn start_block(&mut self, typed: Typed) -> bool {
        let line_start = paragraph::start(&self.text, typed.start);
        let start = line_start + indent_of(&self.text[line_start..typed.end]);
        if block_prefix_text(self.line_at(line_start)).is_some()
            || start >= typed.start
            || self.is_code(start)
            || !self.was_typed(start..typed.start)
        {
            return false;
        }
        let kind = match &self.text[start..typed.start] {
            "-" | "*" => BlockKind::Bullet,
            "1)" => BlockKind::Number,
            _ => return false,
        };
        self.as_one_edit(|document| {
            document.replace_runs(start..typed.end, "", &[], None, start);
            document.toggle_block(kind, start, start);
        });
        true
    }

    fn is_code(&self, at: usize) -> bool {
        self.style_at(at)
            .is_some_and(|style| style.marks & super::CODE != 0)
    }

    /// Makes `change` one step for undo. What is typed next looks as what was typed before.
    fn as_one_edit(&mut self, change: impl FnOnce(&mut Self)) {
        let before = Snapshot {
            text: self.text.clone(),
            styles: self.styles.clone(),
            empty_paragraph: self.empty_paragraph,
            typing_style: self.typing_style.clone(),
            typing_override: self.typing_override,
            selection: self.selection,
        };
        let undo = std::mem::take(&mut self.undo);
        let text_changes = self.text_changes.clone();
        let text_changes_since = self.text_changes_since;
        change(self);
        self.undo = undo;
        self.text_changes = text_changes;
        self.text_changes_since = text_changes_since;
        let caret = paragraph::valid_offset(&self.text, self.selection.1);
        self.typing_style = super::CharacterStyle {
            paragraph: self.paragraph_style(caret),
            heading: self.typing_style.heading,
            ..before.typing_style.clone()
        };
        self.typing_override = Some(caret);
        self.commit_edit(before);
    }
}

#[cfg(test)]
#[path = "as_you_type_tests.rs"]
mod tests;
