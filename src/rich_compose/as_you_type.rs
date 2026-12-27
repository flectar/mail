//! What typed characters turn into while a message is written. Each change is an edit of its
//! own after the typed one, so undo brings back exactly what was typed.

use super::{BOLD, CODE, ITALIC, STRIKE};
use super::{BlockKind, ComposeSelection, Followed, RichComposeDocument, Snapshot};
use super::{block_prefix_text, indent_of, line_prefix_len, paragraph, splice_plain, to_i32};
use std::ops::Range;
use std::sync::Arc;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory as _};

/// The Markdown that counts while typing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Markdown {
    Off,
    /// What an event's description can hold: no headings, code or lines across.
    Description,
    Message,
}

/// The characters that can be part of a mark.
const MARKS: &str = "-*_~`[]()#>1";
/// How far back a mark is looked for, in bytes.
const MAX_LOOK_BACK: usize = 4_000;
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
    /// Where what was typed together with it starts.
    from: usize,
    start: usize,
    end: usize,
}

impl RichComposeDocument {
    /// [`Self::synchronize_key_edit`] for text the person typed, also through an input method
    /// or an on-screen keyboard. A paste goes there directly, but for one from Android's own
    /// text menu, which looks the same as typing. [`Self::typed_since`] leaves out all of those
    /// but a single character, or a word with one mark behind it.
    pub(crate) fn type_text(
        &mut self,
        new_text: &str,
        anchor: i32,
        cursor: i32,
        key_text: &str,
        markdown: Markdown,
    ) -> ComposeSelection {
        // An on-screen keyboard's Backspace comes as the text without the character.
        if anchor == cursor
            && self.deletes_before_caret(new_text, cursor)
            && let Some(selection) = self.take_back_automatic()
        {
            return selection;
        }
        let revision = self.revision;
        let entered = self.line_end_entered(new_text, cursor);
        let selection = self.synchronize_key_edit(new_text, anchor, cursor, key_text);
        let Some(typed) = entered
            .and_then(|at| self.entered_at(at))
            .or_else(|| self.typed_since(revision, key_text))
        else {
            return selection;
        };
        self.follow_marks(typed);
        self.remember_mark(typed);
        if self.change_typed(typed, markdown) {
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

    /// Where in `new_text` a line end was typed, when that is all that is new in it.
    fn line_end_entered(&self, new_text: &str, cursor: i32) -> Option<usize> {
        let end = usize::try_from(cursor).ok()?;
        let above = new_text.get(..end)?.strip_suffix('\n')?;
        (self.text.starts_with(above)
            && self.text.len() < new_text.len()
            && self.text[above.len()..].ends_with(&new_text[end..]))
        .then_some(above.len())
    }

    /// The line end typed at `at`. The next line can have the marker of a list's next item.
    fn entered_at(&self, at: usize) -> Option<Typed> {
        if self.text.as_bytes().get(at) != Some(&b'\n') {
            return None;
        }
        let end = at + 1;
        let caret = to_i32(end + line_prefix_len(self.line_at(end)));
        (self.selection == (caret, caret)).then_some(Typed {
            character: '\n',
            from: at,
            start: at,
            end,
        })
    }

    /// The character typed by the edit after `revision`: one alone, one that a key gives together
    /// with others, as a dead key can, or one behind the word that a keyboard hands over with
    /// it. Other longer pieces are from the keyboard's clipboard or spoken.
    fn typed_since(&self, revision: u64, key_text: &str) -> Option<Typed> {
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
        (inserted == key_text
            || self.text[change.start..start]
                .chars()
                .all(|character| is_word(character) || matches!(character, '\'' | '’')))
        .then_some(Typed {
            character,
            from: change.start,
            start,
            end: change.new_end,
        })
    }

    /// Moves the remembered marks to where they are now, and forgets those of other lines.
    fn follow_marks(&mut self, typed: Typed) {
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
        self.typed_marks.at = marks;
    }

    fn remember_mark(&mut self, typed: Typed) {
        let marks = &mut self.typed_marks.at;
        let place = marks.partition_point(|at| *at < typed.from);
        let typed = self.text[typed.from..typed.end]
            .char_indices()
            .filter(|(_, character)| MARKS.contains(*character))
            .map(|(at, _)| typed.from + at);
        marks.splice(place..place, typed);
        marks.drain(..marks.len().saturating_sub(MAX_MARKS));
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
    fn change_typed(&mut self, typed: Typed, markdown: Markdown) -> bool {
        if typed.character == ' ' && self.start_block(typed, markdown) {
            return true;
        }
        if markdown == Markdown::Off {
            return false;
        }
        if markdown == Markdown::Message && typed.character == '\n' && self.end_mark_line(typed) {
            return true;
        }
        let underscored = self
            .underscores_before(typed)
            .and_then(|end| self.marked_before(end, markdown));
        let Some(underscored) = underscored else {
            return self.end_inline(typed, markdown);
        };
        let removed = underscored.open.len() + underscored.close.len();
        self.as_one_edit(self.typing_style.marks, |document| {
            document.format_marked(underscored);
            let typed = Typed {
                from: typed.start - removed,
                start: typed.start - removed,
                end: typed.end - removed,
                ..typed
            };
            document.follow_marks(typed);
            if document.end_inline(typed, markdown) {
                // Two changes in one can't be followed.
                document.typed_marks.at.clear();
            }
        });
        true
    }

    /// Where underscores end that `typed` shows to be behind a word. Only the next character
    /// tells whether a name goes on there, and after a dot the one behind it, as in
    /// `__init__.py`.
    fn underscores_before(&self, typed: Typed) -> Option<usize> {
        if is_word(typed.character) || matches!(typed.character, '_' | '.' | '/' | '\\') {
            return None;
        }
        let before = &self.text[..typed.start];
        let before = before.strip_suffix('.').unwrap_or(before);
        before.ends_with('_').then_some(before.len())
    }

    /// Formats what the mark typed last ends.
    fn end_inline(&mut self, typed: Typed, markdown: Markdown) -> bool {
        let marked = match typed.character {
            '*' | '~' | '`' => self.marked_before(typed.end, markdown),
            ')' => self.link_before(typed.end, markdown),
            _ => None,
        };
        let Some(marked) = marked else {
            return false;
        };
        self.format_marked(marked);
        true
    }

    /// `- `, `* ` and `1) ` at the start of a paragraph start a list. `1. ` is an item's
    /// marker itself. In Markdown, `# ` to `### ` make a heading and `> ` a quote.
    fn start_block(&mut self, typed: Typed, markdown: Markdown) -> bool {
        let line_start = paragraph::start(&self.text, typed.start);
        let start = line_start + indent_of(&self.text[line_start..typed.end]);
        if block_prefix_text(self.line_at(line_start)).is_some()
            || start >= typed.start
            || self.is_code(start)
            || !self.was_typed(start..typed.start)
        {
            return false;
        }
        let mark = &self.text[start..typed.start];
        let kind = match mark {
            "-" | "*" => BlockKind::Bullet,
            "1)" => BlockKind::Number,
            ">" if markdown != Markdown::Off => BlockKind::Quote,
            "#" | "##" | "###" if markdown == Markdown::Message => {
                let level = mark.len() as u8;
                self.as_one_edit(self.typing_style.marks, |document| {
                    document.replace_runs(start..typed.end, "", &[], None, start);
                    let heading = if start == document.text.len() {
                        document.typing_style.heading
                    } else {
                        document.paragraph_heading(line_start)
                    };
                    // Choosing the heading a paragraph has takes it off.
                    if heading != level {
                        document.set_heading(start, start, level);
                    }
                });
                return true;
            }
            _ => return false,
        };
        self.as_one_edit(self.typing_style.marks, |document| {
            document.replace_runs(start..typed.end, "", &[], None, start);
            document.toggle_block(kind, start, start);
        });
        true
    }

    /// Enter behind `---` puts a line across the message, and behind three backticks it turns
    /// code on for what is typed next, or off again.
    fn end_mark_line(&mut self, typed: Typed) -> bool {
        let line_start = paragraph::start(&self.text, typed.start);
        let line = line_start..typed.end;
        let code = self.is_code(line_start);
        if !self.was_typed(line_start..typed.start) {
            return false;
        }
        let toggled = |marks: u8| if code { marks & !CODE } else { marks | CODE };
        match &self.text[line_start..typed.start] {
            "---" if !code => {
                self.as_one_edit(self.typing_style.marks, |document| {
                    document.insert_rule(line.start, line.end);
                });
            }
            "```" if self.line_at(typed.end).is_empty() => {
                self.as_one_edit(toggled(self.typing_style.marks), |document| {
                    document.replace_runs(line, "", &[], None, line_start);
                    // An empty line above others has its style in its line end.
                    if line_start < document.text.len() {
                        document.edit_styles(line_start, line_start + 1, |style| {
                            style.marks = toggled(style.marks);
                        });
                    }
                });
            }
            _ => return false,
        }
        true
    }

    /// The text that the mark ending at `end` closes, with its marks.
    ///
    /// The rules for `*` and `_` are those of CommonMark 0.31.2, section 6.2, and `~~` is
    /// GFM's. Some are stricter here, as they decide before the text is finished, and what
    /// people write in plain mail has to stay:
    /// - Both marks have the same length. Otherwise `**bold*` would be italic before its last
    ///   star is typed.
    /// - An opening mark isn't right behind a letter, a digit or a slash, nor before a dot or a
    ///   slash, and a closing one isn't behind a slash. CommonMark takes the stars out of
    ///   `2*3*4` and of `src/*.rs and lib/*.rs`. Scripts that put no spaces between words are
    ///   exempt from the letters.
    /// - Behind an open backtick everything waits for the closing one, as code goes first.
    /// - Nothing counts within an address.
    fn marked_before(&self, end: usize, markdown: Markdown) -> Option<Marked> {
        let from = self.look_back_from(end);
        let mark = self.text[from..end].chars().next_back()?;
        let length = run_before(&self.text[from..end], mark);
        let close = end - length..end;
        let marks = match (mark, length) {
            ('*' | '_', 1) => ITALIC,
            ('*' | '_', 2) => BOLD,
            ('*' | '_', 3) => BOLD | ITALIC,
            ('~', 2) => STRIKE,
            ('`', 1) if markdown == Markdown::Message => CODE,
            _ => return None,
        };
        let before = self.text[from..close.start].chars().next_back()?;
        let after = self.text[end..].chars().next();
        if after == Some(mark)
            || !self.counts(&close)
            || (mark != '`'
                && (!closes(before, after)
                    || matches!(before, '/' | '\\')
                    || self.in_address(close.start)
                    || (markdown == Markdown::Message && self.waits_for_code(from..close.start))))
        {
            return None;
        }

        let mut at = close.start;
        while let Some(found) = self.text[from..at].rfind(mark) {
            let run_end = from + found + 1;
            let run = run_end - run_before(&self.text[from..run_end], mark);
            at = run;
            if run_end - run != length || run_end == close.start {
                continue;
            }
            let before = self.text[from..run].chars().next_back();
            let after = self.text[run_end..].chars().next();
            let opens = if mark == '`' {
                !before.is_some_and(|before| is_word(before) || before == '\\')
                    && !self.text[run_end..close.start].trim().is_empty()
            } else {
                opens(mark, before, after) && !self.in_address(run)
            };
            if !opens {
                continue;
            }
            let open = run..run_end;
            if !self.counts(&open) {
                return None;
            }
            let content = &self.text[run_end..close.start];
            let padded = mark == '`' && content.starts_with(' ') && content.ends_with(' ');
            return Some(Marked {
                open: open.start..open.end + usize::from(padded),
                close: close.start - usize::from(padded)..close.end,
                format: Format::Marks(marks),
            });
        }
        None
    }

    /// The text of the link whose address ends with the `)` before `end`.
    fn link_before(&self, end: usize, markdown: Markdown) -> Option<Marked> {
        let from = self.look_back_from(end);
        let mut depth = 0;
        let (at, _) = self.text[from..end - 1]
            .char_indices()
            .rev()
            .take_while(|(_, character)| !character.is_whitespace())
            .find(|(_, character)| {
                match character {
                    ')' => depth += 1,
                    '(' => depth -= 1,
                    _ => {}
                }
                depth < 0
            })?;
        let address = from + at + 1..end - 1;
        let url = &self.text[address.clone()];
        let text_end = address.start.checked_sub(2)?;
        if text_end < from
            || self.text.as_bytes()[text_end] != b']'
            || !["https://", "http://", "mailto:"].iter().any(|scheme| {
                url.strip_prefix(scheme)
                    .is_some_and(|rest| !rest.is_empty())
            })
        {
            return None;
        }
        let mut depth = 0;
        let (at, _) = self.text[from..text_end]
            .char_indices()
            .rev()
            .find(|(_, character)| {
                match character {
                    ']' => depth += 1,
                    '[' => depth -= 1,
                    _ => {}
                }
                depth < 0
            })?;
        let open = from + at..from + at + 1;
        let text = open.end..text_end;
        let linked = self.styles.iter().any(|run| {
            run.range.start < text.end
                && run.range.end > text.start
                && (run.style.layout().is_some()
                    || (run.style.link.is_some() && !run.style.link_is_auto))
        });
        if linked
            || self.text[text].trim().is_empty()
            || self.text[from..open.start].ends_with(['!', '\\'])
            || !self.counts(&open)
            || !self.counts(&(text_end..address.start))
            || !self.counts(&(end - 1..end))
            || (markdown == Markdown::Message && self.waits_for_code(from..open.start))
        {
            return None;
        }
        Some(Marked {
            open,
            close: text_end..end,
            format: Format::Link(Arc::from(url)),
        })
    }

    /// Takes the marks away and formats the text between them.
    fn format_marked(&mut self, marked: Marked) {
        let Marked {
            open,
            close,
            format,
        } = marked;
        self.as_one_edit(self.typing_style.marks, |document| {
            let caret = paragraph::valid_offset(&document.text, document.selection.1);
            let mut offsets = [open.end, close.start, caret];
            splice_plain(
                &mut document.text,
                &mut document.styles,
                &[(open, String::new()), (close, String::new())],
                &mut offsets,
            );
            let [start, end, caret] = offsets;
            document.edit_styles(start, end, |style| match &format {
                Format::Marks(marks) => style.marks |= marks,
                Format::Link(link) => {
                    style.link = Some(link.clone());
                    style.link_is_auto = false;
                }
            });
            document.auto_link_urls();
            document.bump_revision();
            document.selection = (to_i32(caret), to_i32(caret));
        });
    }

    /// Where to stop looking for a mark: at the start of the line, or not too far back.
    fn look_back_from(&self, end: usize) -> usize {
        let line_start = paragraph::start(&self.text, end);
        let mut from = line_start.max(end.saturating_sub(MAX_LOOK_BACK));
        while !self.text.is_char_boundary(from) {
            from += 1;
        }
        from
    }

    /// Whether the mark at `range` was typed, and not in code or in an address that links.
    fn counts(&self, range: &Range<usize>) -> bool {
        self.was_typed(range.clone())
            && self
                .style_at(range.start)
                .is_some_and(|style| style.marks & CODE == 0 && !style.link_is_auto)
    }

    /// Whether the word up to `at` is an address.
    fn in_address(&self, at: usize) -> bool {
        self.text[self.look_back_from(at)..at]
            .rsplit(char::is_whitespace)
            .next()
            .is_some_and(|word| word.contains("://"))
    }

    /// Whether an open backtick typed in `range` waits for the one that closes it.
    fn waits_for_code(&self, range: Range<usize>) -> bool {
        self.typed_marks
            .at
            .iter()
            .copied()
            .filter(|at| range.contains(at) && self.text.as_bytes()[*at] == b'`')
            .any(|at| {
                let before = self.text[range.start..at].chars().next_back();
                let after = self.text[at + 1..].chars().next();
                !before.is_some_and(is_word) && after.is_some_and(|after| !after.is_whitespace())
            })
    }

    fn is_code(&self, at: usize) -> bool {
        self.style_at(at)
            .is_some_and(|style| style.marks & CODE != 0)
    }

    /// Makes `change` one step for undo. What is typed next looks as what was typed before, with
    /// these `marks`.
    fn as_one_edit(&mut self, marks: u8, change: impl FnOnce(&mut Self)) {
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
            marks,
            ..before.typing_style.clone()
        };
        self.typing_override = Some(caret);
        self.commit_edit(before);
    }
}

/// A piece of text between two marks.
struct Marked {
    open: Range<usize>,
    close: Range<usize>,
    format: Format,
}

enum Format {
    Marks(u8),
    Link(Arc<str>),
}

/// How many of `mark` `text` ends with.
fn run_before(text: &str, mark: char) -> usize {
    text.len() - text.trim_end_matches(mark).len()
}

/// Whether a run of `mark` between these two opens: CommonMark's left-flanking runs, without
/// those that [`RichComposeDocument::marked_before`] leaves as they are.
fn opens(mark: char, before: Option<char>, after: Option<char>) -> bool {
    let Some(after) = after else {
        return false;
    };
    if after.is_whitespace() || matches!(after, '.' | '/' | '\\') {
        return false;
    }
    match before {
        None => true,
        Some('/' | '\\') => false,
        Some(before) if is_word(before) => mark != '_' && is_unspaced(before) && is_word(after),
        Some(_) => true,
    }
}

/// Whether a run between these two closes: CommonMark's right-flanking runs.
fn closes(before: char, after: Option<char>) -> bool {
    !before.is_whitespace() && (is_word(before) || !after.is_some_and(is_word))
}

/// Anything but spaces, punctuation and symbols.
fn is_word(character: char) -> bool {
    !character.is_whitespace()
        && !matches!(
            character.general_category_group(),
            GeneralCategoryGroup::Punctuation
                | GeneralCategoryGroup::Symbol
                | GeneralCategoryGroup::Other
        )
}

/// A letter of a script that puts no spaces between words: Thai, Lao, Burmese, Khmer, Japanese
/// and Chinese.
fn is_unspaced(character: char) -> bool {
    matches!(character,
        '\u{0E00}'..='\u{0EFF}'
        | '\u{1000}'..='\u{109F}'
        | '\u{1780}'..='\u{17FF}'
        | '\u{3005}'..='\u{3007}'
        | '\u{3040}'..='\u{30FF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{20000}'..='\u{3FFFF}')
}

#[cfg(test)]
#[path = "as_you_type_tests.rs"]
mod tests;
