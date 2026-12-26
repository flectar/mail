//! Pieces too long for a translation service, cut into parts and put
//! together again (#1487).
//!
//! A part ends with a sentence where it can. Unicode's sentence boundaries
//! (UAX #29) know the marks that end one in each script, such as `。`, `؟`
//! and `।`. Thai has none and puts spaces between sentences, so without a
//! mark a part ends at a space, and in a text without either after a whole
//! character. The numbered tags open at a cut are closed in the part before
//! it and opened again in the one after, so that each part's tags match. The
//! white space at a cut isn't sent, as services drop it, and goes back in
//! between the translations.

use super::Piece;
use super::document::{tag_at, unescape};
use unicode_segmentation::UnicodeSegmentation;

/// What a service counts toward its limits.
#[derive(Clone, Copy, Debug)]
pub(super) enum Measure {
    Bytes,
    Characters,
}

impl Measure {
    pub(super) fn of(self, text: &str) -> usize {
        match self {
            Measure::Bytes => text.len(),
            Measure::Characters => text.chars().count(),
        }
    }
}

/// A piece, or a part of one that was too long.
#[derive(Debug)]
pub(super) struct Part {
    /// The index of the piece.
    piece: usize,
    pub(super) text: String,
    /// The tags open at the cut before this part, outermost first.
    reopened: Vec<usize>,
    /// The white space at that cut.
    gap: String,
    /// The character that tells the script before it.
    before: Option<char>,
}

impl Part {
    /// Whether it has something a reader would miss the translation of. An
    /// address, a file name or an order number is the same in every
    /// language, so a service may well leave it out.
    fn has_prose(&self) -> bool {
        let mut text = String::with_capacity(self.text.len());
        for item in items(&self.text) {
            match item.what {
                What::Char(c) => text.push(c),
                What::Kept => text.push(' '),
                What::Open(_) | What::Close(_) => {}
            }
        }
        text.split_whitespace()
            .any(|word| word.chars().any(char::is_alphabetic) && !same_everywhere(word))
    }
}

/// An address, a file or domain name, or letters mixed with digits. Only
/// ASCII, as a script without spaces has whole sentences in one word.
fn same_everywhere(word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric());
    word.is_ascii()
        && (word.contains("://")
            || word.contains(['@', '_'])
            || word.contains(|c: char| c.is_ascii_digit())
            || word.split('.').count() > 1 && word.split('.').all(|part| !part.is_empty()))
}

/// The parts of the pieces worth sending, each at most `limit` long. A piece
/// that is `translated` already isn't sent, so it stays whole.
pub(super) fn split(
    pieces: &[Piece],
    limit: usize,
    measure: Measure,
    translated: impl Fn(&str) -> bool,
) -> Vec<Part> {
    let mut parts = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        if !piece.text.trim().is_empty() {
            let limit = if translated(&piece.text) {
                usize::MAX
            } else {
                limit
            };
            cut(index, &piece.text, limit, measure, &mut parts);
        }
    }
    parts
}

/// Which of `count` pieces lack the translation of a part with words in it.
pub(super) fn left_out(count: usize, parts: &[Part], translated: &[String]) -> Vec<bool> {
    let mut out = vec![false; count];
    for (part, text) in parts.iter().zip(translated) {
        if text.trim().is_empty() && part.has_prose() {
            out[part.piece] = true;
        }
    }
    out
}

/// The translation of each of `count` pieces from those of their `parts`, or
/// an empty one where the service gave none. A part without one stays as it
/// was.
pub(super) fn join(count: usize, parts: &[Part], translated: &[String]) -> Vec<String> {
    let mut out = vec![String::new(); count];
    let mut rest = parts;
    let mut translated = translated;
    while let Some(first) = rest.first() {
        let same = rest.iter().take_while(|part| part.piece == first.piece);
        let same = same.count();
        let (these, others) = rest.split_at(same);
        let (texts, more) = translated.split_at(same.min(translated.len()));
        (rest, translated) = (others, more);
        if texts.iter().all(|text| text.trim().is_empty()) {
            continue;
        }
        let mut whole = String::new();
        for (at, (part, text)) in these.iter().zip(texts).enumerate() {
            let text = if text.trim().is_empty() {
                &part.text
            } else {
                text
            };
            if at == 0 {
                whole.push_str(text);
            } else {
                append(&mut whole, part, text);
            }
        }
        out[first.piece] = whole;
    }
    out
}

/// Something in a piece's text: a tag, or a character, which may be written
/// as an entity.
#[derive(Clone, Copy)]
struct Item {
    start: usize,
    end: usize,
    what: What,
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    Char(char),
    /// `<xN/>`: a line break, an image or the like.
    Kept,
    Open(usize),
    Close(usize),
}

impl What {
    /// Notes in `open` the tags that are open after it.
    fn note(self, open: &mut Vec<usize>) {
        match self {
            What::Open(id) => open.push(id),
            What::Close(_) => {
                open.pop();
            }
            What::Char(_) | What::Kept => {}
        }
    }
}

fn items(text: &str) -> Vec<Item> {
    let mut items = Vec::with_capacity(text.len());
    let mut start = 0;
    while let Some(c) = text[start..].chars().next() {
        let rest = &text[start..];
        let (what, length) = match c {
            '<' => match tag_at(rest) {
                Some(('x', _, _, length)) => (What::Kept, length),
                Some((_, false, id, length)) => (What::Open(id), length),
                Some((_, true, id, length)) => (What::Close(id), length),
                None => (What::Char(c), 1),
            },
            '&' => ["&amp;", "&lt;", "&gt;"]
                .into_iter()
                .find(|entity| rest.starts_with(entity))
                .and_then(|entity| Some((unescape(entity).chars().next()?, entity.len())))
                .map_or((What::Char(c), 1), |(c, length)| (What::Char(c), length)),
            c => (What::Char(c), c.len_utf8()),
        };
        let end = start + length;
        items.push(Item { start, end, what });
        start = end;
    }
    items
}

fn opening(open: &[usize]) -> String {
    open.iter().map(|id| format!("<g{id}>")).collect()
}

fn closing(open: &[usize]) -> String {
    open.iter().rev().map(|id| format!("</g{id}>")).collect()
}

/// How good a place to cut is.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Place {
    /// Within what reads as one character.
    None,
    Character,
    /// After a space, a line break or a comma of a script without spaces.
    Phrase,
    Sentence,
}

/// How good a cut in front of each of the `seen` items is.
fn places(seen: &[What]) -> Vec<Place> {
    // The text as it reads, without its tags. What is kept stands for itself.
    let mut plain = String::new();
    let mut index = Vec::with_capacity(seen.len());
    for what in seen {
        index.push(plain.len());
        plain.push(match what {
            What::Char(c) => *c,
            _ => '\u{fffc}',
        });
    }
    let mut places = vec![Place::None; seen.len()];
    let mut note = |at: usize, place| {
        if let Ok(at) = index.binary_search(&at) {
            places[at] = place;
        }
    };
    for (at, _) in plain.grapheme_indices(true) {
        note(at, Place::Character);
    }
    for (at, c) in plain.char_indices() {
        if c.is_whitespace() || matches!(c, '\u{fffc}' | '，' | '、' | '；') {
            note(at + c.len_utf8(), Place::Phrase);
        }
    }
    for (at, _) in plain.split_sentence_bound_indices() {
        note(at, Place::Sentence);
    }
    places
}

fn is_space(what: What) -> bool {
    matches!(what, What::Char(c) if c.is_whitespace())
}

/// Adds `text` to `parts`, cut where it is longer than `limit`.
fn cut(piece: usize, text: &str, limit: usize, measure: Measure, parts: &mut Vec<Part>) {
    let mut next = Part {
        piece,
        text: String::new(),
        reopened: Vec::new(),
        gap: String::new(),
        before: None,
    };
    if measure.of(text) <= limit {
        next.text = text.to_owned();
        parts.push(next);
        return;
    }
    let items = items(text);
    let raw = |item: &Item| &text[item.start..item.end];
    // What a reader sees, by its place among the items.
    let seen = (0..items.len())
        .filter(|&at| matches!(items[at].what, What::Char(_) | What::Kept))
        .collect::<Vec<_>>();
    let whats = seen.iter().map(|&at| items[at].what).collect::<Vec<_>>();
    let places = places(&whats);

    // The first item of the part, and the first that is seen.
    let (mut from, mut first) = (0, 0);
    // The tags open there.
    let mut inside = Vec::new();
    loop {
        // How much fits, with the tags that its end would have to close.
        let mut open = inside.clone();
        let mut size = measure.of(&next.text);
        let mut fits = first;
        let mut whole = true;
        for item in &items[from..] {
            size += measure.of(raw(item));
            item.what.note(&mut open);
            if matches!(item.what, What::Char(_) | What::Kept) {
                if fits > first && size + measure.of(&closing(&open)) > limit {
                    whole = false;
                    break;
                }
                fits += 1;
            }
        }
        // The best place to cut in what fits: the last end of a sentence,
        // unless that leaves the part short.
        let end = if whole {
            seen.len()
        } else {
            let find = |place: Place, after: usize| {
                (after + 1..=fits).rev().find(|&at| places[at] >= place)
            };
            find(Place::Sentence, first + (fits - first) / 3)
                .or_else(|| find(Place::Phrase, first))
                .or_else(|| find(Place::Character, first))
                .unwrap_or(fits)
        };
        // Where the text goes on after the white space there.
        let after = (end..seen.len())
            .find(|&at| !is_space(whats[at]))
            .unwrap_or(seen.len());
        if after == seen.len() {
            next.text.push_str(&text[items[from].start..]);
            parts.push(next);
            return;
        }
        let kept = (first + 1..=end)
            .rev()
            .find(|&at| !is_space(whats[at - 1]))
            .unwrap_or(end);

        let mut open = inside.clone();
        let stop = seen[kept - 1] + 1;
        for item in &items[from..stop] {
            item.what.note(&mut open);
        }
        next.text
            .push_str(&text[items[from].start..items[stop - 1].end]);
        next.text.push_str(&closing(&open));
        let mut following = Part {
            piece,
            text: String::new(),
            reopened: Vec::new(),
            gap: String::new(),
            before: telling(whats[..kept].iter().rev().copied()),
        };
        parts.push(next);
        // What closes at the cut is closed already. What opens there goes
        // with the text after it.
        let mut opened = String::new();
        for item in &items[stop..seen[after]] {
            item.what.note(&mut open);
            match item.what {
                What::Char(_) => following.gap.push_str(raw(item)),
                What::Close(_) if opened.is_empty() => {}
                _ => {
                    if opened.is_empty() {
                        following.reopened = open.clone();
                        following.reopened.pop();
                    }
                    opened.push_str(raw(item));
                }
            }
        }
        if opened.is_empty() {
            following.reopened = open.clone();
        }
        following.text = opening(&following.reopened) + &opened;
        inside = open;
        (from, first, next) = (seen[after], after, following);
    }
}

/// The tag that `text` ends with, and where it starts.
fn last_tag(text: &str) -> Option<(char, bool, usize, usize)> {
    let at = text.rfind('<').filter(|_| text.ends_with('>'))?;
    let (kind, closing, id, length) = tag_at(&text[at..])?;
    (at + length == text.len()).then_some((kind, closing, id, at))
}

/// The character that tells the script of a text that is `seen` from a cut on:
/// the first letter, past quotes and other marks that many scripts share, or
/// else the first mark. `None` if something kept is at the cut.
fn telling(seen: impl IntoIterator<Item = What>) -> Option<char> {
    let mut mark = None;
    for what in seen {
        match what {
            What::Char(c) if c.is_alphabetic() || without_spaces(c) => return Some(c),
            What::Char(c) => mark = mark.or(Some(c)),
            What::Kept => break,
            What::Open(_) | What::Close(_) => {}
        }
    }
    mark
}

/// Adds the translation `text` of `part` to that of the parts before it.
fn append(whole: &mut String, part: &Part, text: &str) {
    let (mut left, mut right) = (whole.trim_end(), text.trim_start());
    // Takes the tags closed and opened for the cut out again. Where a
    // service moved words out of them that can't be done: the tags then
    // don't match, and the caller translates the text between them instead.
    let mut matched = true;
    for &id in &part.reopened {
        match last_tag(left) {
            Some(('g', true, closed, at)) if closed == id => left = left[..at].trim_end(),
            _ => matched = false,
        }
        match tag_at(right).filter(|_| right.starts_with('<')) {
            Some(('g', false, opened, length)) if opened == id => {
                right = right[length..].trim_start();
            }
            _ => matched = false,
        }
    }
    if !matched {
        (left, right) = (whole.trim_end(), text.trim_start());
    }
    let what = |item: Item| item.what;
    let gap = gap(
        part,
        telling(items(left).into_iter().rev().map(what)),
        telling(items(right).into_iter().map(what)),
    );
    let length = left.len();
    let right = format!("{gap}{right}");
    whole.truncate(length);
    whole.push_str(&right);
}

/// The white space between two translations: what the text had there, but as
/// the language it is in now has it. Chinese and Japanese put none between
/// sentences, and most others do. Thai and its neighbors do too, but put none
/// between words, where a long sentence can be cut.
fn gap(part: &Part, left: Option<char>, right: Option<char>) -> &str {
    let (Some(before), Some(left), Some(right)) = (part.before, left, right) else {
        return &part.gap;
    };
    let joined =
        |c| without_spaces(c) || spaces_between_phrases(before) && spaces_between_phrases(c);
    match part.gap.as_str() {
        "" if joined(before) && !joined(left) && !joined(right) => " ",
        " " if !without_spaces(before)
            && without_spaces(left)
            && (is_mark(left) || without_spaces(right)) =>
        {
            ""
        }
        gap => gap,
    }
}

/// Whether `c` is of Chinese or Japanese, which are written without spaces.
fn without_spaces(c: char) -> bool {
    matches!(c,
        '\u{2e80}'..='\u{312f}'
        | '\u{3190}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{fe30}'..='\u{fe4f}'
        | '\u{ff00}'..='\u{ff9f}'
        | '\u{20000}'..='\u{3ffff}')
}

/// Whether `c` is of Thai, Lao, Burmese or Khmer, which put spaces between
/// sentences and phrases but none between words.
fn spaces_between_phrases(c: char) -> bool {
    matches!(c,
        '\u{0e00}'..='\u{0eff}'
        | '\u{1000}'..='\u{109f}'
        | '\u{1780}'..='\u{17ff}'
        | '\u{19e0}'..='\u{19ff}'
        | '\u{a9e0}'..='\u{a9ff}'
        | '\u{aa60}'..='\u{aa7f}')
}

/// Whether `c` is one of the marks of Chinese or Japanese, as wide as a
/// character.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{3001}'..='\u{303f}' | '\u{ff00}'..='\u{ff65}') && !c.is_alphanumeric()
}

#[cfg(test)]
#[path = "parts_tests.rs"]
mod tests;
