//! Whether a quote says nothing that the message it quotes doesn't say. Its
//! letters and numbers decide, and the signs that change what is said. Programs
//! change quotation marks, dashes and the marks of a list or of bold words. They
//! add addresses and take them out, and mailing lists put a footer below what
//! they send. Anything else that the quote has and the message hasn't is new.

use super::words::{ComparedText, PICTURE};
use crate::link_safety::unwrapped;
use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use url::Url;

/// So many places in the earlier message are tried for one quote, and so many
/// words compared for a message, that this never takes long.
const MOST_STARTS: usize = 64;
const MOST_STEPS: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// Letters and numbers, with the signs that belong to a number.
    Letters,
    /// Signs that stand alone.
    Signs,
    /// The address of a page or a person.
    Address,
    Picture,
}

/// What is compared as one.
#[derive(Clone, Debug)]
pub(super) struct Word {
    kind: Kind,
    place: Range<usize>,
    /// The address that it is, as [`address`] has it.
    address: Box<str>,
    /// It begins a line or a cell, or stands behind quote marks that do.
    begins_line: bool,
}

/// Signs that programs can write otherwise. A question mark, a full stop, a
/// comma and round brackets are none of them.
fn is_loose(c: char) -> bool {
    is_quotation_mark(c)
        || is_emphasis(c)
        || is_bullet(c)
        || matches!(c, '-' | '/' | '<' | '>' | '[' | ']' | '|')
}

/// Whether this is a sign that an address leaves behind, as the brackets around
/// one.
pub(super) fn is_bracket(word: &str) -> bool {
    matches!(word, "<" | ">" | "[" | "]" | "(" | ")")
}

/// Emoji, arrows and other signs that are pictures, without those that lines
/// and boxes are drawn with.
fn is_pictograph(c: char) -> bool {
    matches!(c, '\u{2190}'..='\u{24ff}' | '\u{25a0}'..='\u{2bff}' | '\u{1f000}'..='\u{1faff}')
}

/// Where such pictures stand, each with its color, joined parts or second
/// letter of a flag.
fn pictographs(piece: &str) -> Vec<Range<usize>> {
    if !piece.contains(is_pictograph) {
        return Vec::new();
    }
    piece
        .grapheme_indices(true)
        .filter(|(_, sign)| sign.starts_with(is_pictograph))
        .map(|(at, sign)| at..at + sign.len())
        .collect()
}

fn is_quotation_mark(c: char) -> bool {
    matches!(c, '"' | '\'' | '`' | '„' | '‚' | '«' | '»' | '‹' | '›')
}

/// What programs write around bold and underlined words in plain text.
fn is_emphasis(c: char) -> bool {
    matches!(c, '*' | '_')
}

fn is_bullet(c: char) -> bool {
    matches!(c, '•' | '·')
}

/// More quotation marks than this in a row are none that a program put there.
const MOST_MARKS: usize = 8;

/// Whether the sign at `at` can change what is said, so that a quote without
/// it says something else. Only where programs put one doesn't it: a quotation
/// mark around letters, and the signs that [`put_by_programs`] finds (`is_put`).
/// In doubt it counts. `steps` grows with each character that is looked at.
fn counts(piece: &[char], at: usize, is_put: bool, steps: &mut usize) -> bool {
    let sign = piece[at];
    let (before, after) = (&piece[..at], &piece[at + 1..]);
    let is_letter = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
    if !is_loose(sign) || is_letter(before.last()) && is_letter(after.first()) {
        return true;
    }
    if !is_quotation_mark(sign) {
        return !is_put;
    }
    let mut is_mark = |c: &&char| {
        *steps += 1;
        is_quotation_mark(**c) || is_emphasis(**c)
    };
    let left = before.iter().rev().take(MOST_MARKS);
    let left = left.take_while(&mut is_mark).count();
    let right = after.iter().take(MOST_MARKS);
    let right = right.take_while(&mut is_mark).count();
    if left + right >= MOST_MARKS {
        return true;
    }
    let (before, after) = (&before[..before.len() - left], &after[right..]);
    let (last, next) = (before.last(), after.first());
    let is_single = is_letter(last) && !is_letter(before.iter().rev().nth(1));
    // Feet, inches and minutes, or a name with a mark of its own.
    if last.is_some_and(|c| c.is_numeric()) || is_single {
        let opens = |c: &char| {
            *c == sign
                || matches!(
                    (*c, sign),
                    ('„', '"') | ('‚', '\'') | ('«', '»') | ('»', '«') | ('‹', '›') | ('›', '‹')
                )
        };
        let opening = piece[..at].iter().take(MOST_MARKS);
        return !opening
            .inspect(|_| *steps += 1)
            .take_while(|c| !c.is_alphanumeric())
            .any(opens);
    }
    let is_plain = |c: &char| c.is_alphanumeric() || ".,;:!?(){}。、，；：！？（）".contains(*c);
    [last, next].into_iter().flatten().any(|c| !is_plain(c))
}

/// Where the signs stand that programs put there: the pairs around bold or
/// underlined words, both in the same line or the second in the next one, as
/// programs break lines, and the sign before an item at the start of a line.
fn put_by_programs(text: &ComparedText) -> HashSet<usize> {
    let mut put = HashSet::new();
    let mut opened = [const { (0, Vec::new()) }; 2];
    let mut ends = text.line_ends.iter().copied().peekable();
    let mut written = text.written_lines.iter().copied().peekable();
    let (mut from, mut line) = (0, 0);
    for piece in text.text.split(' ') {
        let mut begins_line = from == 0;
        while ends.next_if(|&end| end <= from).is_some() {
            line += 1;
            begins_line = true;
        }
        while let Some(start) = written.next_if(|&start| start <= from) {
            begins_line |= start == from;
        }
        let mut signs = piece.chars();
        if begins_line
            && signs.next().is_some_and(is_bullet)
            && signs.next().is_some_and(char::is_alphabetic)
        {
            put.insert(from);
        }
        let is_letter = |c: char| c.is_alphanumeric();
        if let (Some(first), Some(last)) = (piece.find(is_letter), piece.rfind(is_letter)) {
            for (mark, (opened_in, open)) in ['*', '_'].into_iter().zip(&mut opened) {
                let places = |range: Range<usize>| {
                    let start = from + range.start;
                    let marks = piece[range].match_indices(mark);
                    marks.map(|(at, _)| start + at).collect::<Vec<_>>()
                };
                let (opens, closes) = (places(0..first), places(last..piece.len()));
                if !opens.is_empty() {
                    (*opened_in, *open) = (line, opens);
                }
                if !closes.is_empty() {
                    let open = std::mem::take(open);
                    if open.len() == closes.len() && line <= *opened_in + 1 {
                        put.extend(open.into_iter().chain(closes));
                    }
                }
            }
        }
        from += piece.len() + 1;
    }
    put
}

/// Signs that end a sentence: the common ones with Unicode's property
/// `Sentence_Terminal`, the Greek question mark and the signs of Khmer.
fn is_sentence_end(c: char) -> bool {
    matches!(
        c,
        '.' | '!' | '?' | '\u{37e}' | '\u{589}' | '\u{61d}'..='\u{61f}' | '\u{6d4}'
            | '\u{964}' | '\u{965}' | '\u{104a}' | '\u{104b}' | '\u{1362}' | '\u{1367}'
            | '\u{17d4}' | '\u{17d5}' | '\u{203c}' | '\u{203d}' | '\u{2047}'..='\u{2049}'
            | '\u{3002}' | '\u{ff01}' | '\u{ff0e}' | '\u{ff1f}' | '\u{ff61}'
    )
}

/// Whether a sentence ends with this word. Signs, emoji and pictures that stand
/// alone don't tell.
pub(super) fn ends_sentence(word: &str) -> Option<bool> {
    let end = word.trim_end_matches(|c| is_loose(c) || ")}”’）」』】》".contains(c));
    let ends = end.ends_with(is_sentence_end);
    (ends || word.contains(char::is_alphanumeric)).then_some(ends)
}

/// Whether a sentence ends with the sign at `at` and another one begins right
/// behind it, as in Chinese and Japanese or where someone left out the space.
/// Full stops stand in numbers, names of files and abbreviations too.
fn ends_sentence_without_space(piece: &[char], at: usize) -> bool {
    let Some(next) = piece.get(at + 1) else {
        return false;
    };
    match piece[at] {
        '.' => next.is_uppercase() && at > 0 && piece[at - 1].is_lowercase(),
        '\u{ff0e}' => false,
        // A face, an arrow or "+1" can follow, too.
        c => {
            is_sentence_end(c)
                && (next.is_alphanumeric() || matches!(next, '+' | '-' | ':' | ';' | '('))
        }
    }
}

fn is_address(piece: &str) -> bool {
    piece.contains("://")
        || piece.starts_with("www.")
        || piece.starts_with("mailto:")
        || piece
            .split_once('@')
            .is_some_and(|(name, host)| !name.is_empty() && host.contains('.'))
}

/// An address without what programs add to it or leave out, and without the
/// link checker that a mail service puts before it.
pub(super) fn address(written: &str) -> Cow<'_, str> {
    let address = written.trim();
    let address = address.strip_prefix("mailto:").unwrap_or(address);
    let checked = Url::parse(address).ok().and_then(|url| {
        let page = unwrapped(&url);
        (*page != url).then(|| page.to_string())
    });
    match checked {
        Some(page) => Cow::Owned(page.strip_suffix('/').unwrap_or(&page).to_owned()),
        None => Cow::Borrowed(address.strip_suffix('/').unwrap_or(address)),
    }
}

/// The words of a message, in order.
pub(super) fn words(text: &ComparedText) -> Vec<Word> {
    words_in(text, &mut 0)
}

/// The same, with the number of the `steps` that the signs in it take.
pub(super) fn words_in(text: &ComparedText, steps: &mut usize) -> Vec<Word> {
    let written = text.text.as_str();
    let put = put_by_programs(text);
    let mut all = Vec::new();
    let mut from = 0;
    for piece in written.split(' ') {
        let place = from..from + piece.len();
        from = place.end + 1;
        if !is_address(piece) {
            add(&mut all, written, &put, place, steps);
            continue;
        }
        // Some programs write it right behind the words of its link.
        let edge = |c: char| matches!(c, '<' | '>' | '[' | ']' | '"');
        let mut at = place.start;
        let mut other = at;
        let is_mark = |c: char| is_quotation_mark(c) && c != '\'';
        for part in piece.split_inclusive(edge) {
            let inner = part.trim_end_matches(edge);
            let start = at + inner.len() - inner.trim_start_matches(is_loose).len();
            // Its own last sign is no program's.
            let mut end = at + inner.trim_end_matches(is_mark).len();
            while written[..end].ends_with(is_emphasis) && put.contains(&(end - 1)) {
                end -= 1;
            }
            at += part.len();
            if is_address(inner) && start < end {
                // Without the sign that opens the address.
                let words = written[other..start].strip_suffix(edge);
                let words = words.unwrap_or(&written[other..start]);
                add_beside(&mut all, written, &put, other..other + words.len(), steps);
                all.push(Word {
                    kind: Kind::Address,
                    place: start..end,
                    address: address(&written[start..end]).into(),
                    begins_line: false,
                });
                other = at;
            }
        }
        add_beside(&mut all, written, &put, other..place.end, steps);
    }
    let mut ends = text.line_ends.iter().copied().peekable();
    let mut before = 0;
    for (index, word) in all.iter_mut().enumerate() {
        word.begins_line = index == 0;
        while let Some(end) = ends.next_if(|&end| end <= word.place.start) {
            word.begins_line |= end >= before;
        }
        before = word.place.end;
    }
    for index in 1..all.len() {
        let mark = &all[index - 1];
        let quoted = mark.kind == Kind::Signs && mark.begins_line;
        let quoted = quoted && written[mark.place.clone()].bytes().all(|byte| byte == b'>');
        all[index].begins_line |= quoted;
    }
    all
}

/// The words beside an address in the same piece. Programs put brackets,
/// quotation marks and stars around one, but no dashes.
fn add_beside(
    all: &mut Vec<Word>,
    text: &str,
    put: &HashSet<usize>,
    place: Range<usize>,
    steps: &mut usize,
) {
    if !text[place.clone()].chars().all(|c| is_loose(c) && c != '-') {
        add(all, text, put, place, steps);
    }
}

/// The words in a piece without white space or an address.
fn add(
    all: &mut Vec<Word>,
    text: &str,
    put: &HashSet<usize>,
    place: Range<usize>,
    steps: &mut usize,
) {
    let piece = &text[place.clone()];
    let mut push = |kind, place| {
        all.push(Word {
            kind,
            place,
            address: Box::default(),
            begins_line: false,
        });
    };
    if !piece.is_empty() && piece.chars().all(is_loose) {
        push(Kind::Signs, place);
        return;
    }
    let mut start = None;
    let signs: Vec<char> = piece.chars().collect();
    let mut pictures = pictographs(piece).into_iter().peekable();
    for (index, (at, c)) in piece.char_indices().enumerate() {
        // A picture is a word of its own, with the signs behind it.
        let begins_picture = pictures.peek().is_some_and(|picture| picture.start == at);
        let ends_picture = pictures
            .next_if(|picture| picture.end == at + c.len_utf8())
            .is_some();
        let at = place.start + at;
        if begins_picture && let Some(start) = start.take() {
            push(Kind::Letters, start..at);
        }
        if c != PICTURE && counts(&signs, index, put.contains(&at), steps) {
            let from = *start.get_or_insert(at);
            let next = signs.get(index + 1);
            if ends_picture && next.is_some_and(|c| c.is_alphanumeric())
                || ends_sentence_without_space(&signs, index)
            {
                push(Kind::Letters, from..at + c.len_utf8());
                start = None;
            }
        } else if let Some(start) = start.take() {
            push(Kind::Letters, start..at);
        }
        if c == PICTURE {
            push(Kind::Picture, at..at + c.len_utf8());
        }
    }
    if let Some(start) = start {
        push(Kind::Letters, start..place.end);
    }
}

/// A message with its words, for comparing it with others.
pub(super) struct Words<'a> {
    text: &'a ComparedText,
    all: &'a [Word],
}

impl<'a> Words<'a> {
    pub(super) fn new(text: &'a ComparedText, all: &'a [Word]) -> Self {
        Self { text, all }
    }

    pub(super) fn len(&self) -> usize {
        self.all.len()
    }

    /// The number of the first word from this place on.
    pub(super) fn from(&self, start: usize) -> usize {
        self.all.partition_point(|word| word.place.start < start)
    }

    pub(super) fn begins_line(&self, index: usize) -> bool {
        self.all.get(index).is_some_and(|word| word.begins_line)
    }

    pub(super) fn at(&self, index: usize) -> &'a str {
        self.all
            .get(index)
            .map_or("", |word| &self.text.text[word.place.clone()])
    }

    pub(super) fn is(&self, index: usize, kind: Kind) -> bool {
        self.all.get(index).is_some_and(|word| word.kind == kind)
    }

    /// The address that this word is, or nothing.
    pub(super) fn address(&self, index: usize) -> &'a str {
        self.all.get(index).map_or("", |word| &word.address)
    }

    /// The addresses from this place on, in the message and behind its words.
    pub(super) fn addresses(&self, start: usize) -> HashSet<&'a str> {
        let links = self.text.links.iter();
        let links = links.filter(|(link, _)| link.end >= start);
        let links = links.map(|(_, link)| &**link);
        let words = self.all[self.from(start)..].iter();
        let words = words.map(|word| &*word.address);
        links.chain(words.filter(|word| !word.is_empty())).collect()
    }

    /// Where the lines of plain text begin as they are written.
    pub(super) fn written_lines(&self) -> &'a [usize] {
        &self.text.written_lines
    }

    /// Whether the line at `place` is one that programs put above a message.
    pub(super) fn is_above_message(&self, place: usize) -> bool {
        self.text.is_above_message(place)
    }

    /// Where this word begins.
    pub(super) fn place(&self, index: usize) -> usize {
        self.all.get(index).map_or(0, |word| word.place.start)
    }

    /// The words above its quote, without those in it.
    pub(super) fn above_quote(self) -> Self {
        let quote = self.text.quotes().next().unwrap_or(usize::MAX);
        let all = &self.all[..self.from(quote)];
        Self { all, ..self }
    }

    /// Whether it stands beside this word, or behind the words there. Two
    /// addresses that changed places are no longer the same.
    fn knows_at(&self, index: usize, sought: &str) -> bool {
        // More links than that hold no words.
        const MOST_LINKS: usize = 16;
        let beside = index.saturating_sub(1)..=index.min(self.all.len().saturating_sub(1));
        let (Some(first), Some(last)) =
            (self.all.get(*beside.start()), self.all.get(*beside.end()))
        else {
            return false;
        };
        let (from, to) = (first.place.start, last.place.end);
        let links = &self.text.links;
        let links = &links[..links.partition_point(|(link, _)| link.start <= to)];
        links
            .iter()
            .rev()
            .take(MOST_LINKS)
            .any(|(link, page)| **page == *sought && link.end >= from)
            || beside
                .into_iter()
                .any(|index| self.address(index) == sought)
    }

    /// Whether signs begin a line there that mark it as quoted.
    pub(super) fn is_quote_mark(&self, index: usize) -> bool {
        self.is(index, Kind::Signs)
            && self.all[index].begins_line
            && self.at(index).chars().all(|c| c == '>')
    }

    /// Whether a sign begins a line there as it does before an item.
    fn is_bullet(&self, index: usize) -> bool {
        self.is(index, Kind::Signs)
            && self.all[index].begins_line
            && self.at(index).chars().all(|c| "-*•·".contains(c))
    }

    /// Whether these are only signs that stand before an item, or rule off
    /// what follows.
    pub(super) fn is_rule(&self, index: usize) -> bool {
        self.is(index, Kind::Signs) && self.at(index).chars().all(|c| "-*•·_".contains(c))
    }

    /// Whether a quote says the same without this: a picture, the sign before
    /// an item, or an address that it has at its word `at` in another way.
    fn can_be_left_out(&self, index: usize, quote: &Self, at: usize) -> bool {
        self.all.get(index).is_some_and(|word| match word.kind {
            Kind::Address => quote.knows_at(at, self.address(index)),
            Kind::Picture => true,
            // Before a number it can be a minus.
            Kind::Signs => {
                self.is_bullet(index) && self.at(index + 1).starts_with(char::is_alphabetic)
            }
            Kind::Letters => false,
        })
    }

    /// The word after a footer that begins at this one, as Mailman's
    /// templates have it (`list:member:generic:footer` and `msg_footer`). It
    /// counts as one only with the list's own name in all of its places, so
    /// nothing else can stand in it.
    pub(super) fn after_footer(&self, index: usize) -> Option<usize> {
        let is_rule = |index| {
            let rule = self.at(index);
            rule.len() >= 40 && rule.bytes().all(|byte| byte == b'_')
        };
        if !is_rule(index) {
            return None;
        }
        let behind_marks = |mut at| {
            while self.is_quote_mark(at) {
                at += 1;
            }
            at
        };
        let mut at = behind_marks(index + 1);
        let mut name = String::new();
        while self.at(at) != "mailing" {
            if !self.is(at, Kind::Letters) || name.len() > 100 {
                return None;
            }
            name.push_str(self.at(at));
            at += 1;
        }
        if self.at(at + 1) != "list" {
            return None;
        }
        at += 2;
        at += usize::from(self.at(at) == "--");
        let letters = |text: &str| -> String {
            text.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        let list = address(self.at(at));
        let (local, host) = list.split_once('@')?;
        if !self.is(at, Kind::Address) || letters(local) != letters(&name) {
            return None;
        }
        at += 1;
        // Programs can put the address of a link behind it.
        let again = |at: usize, sought: &str| {
            usize::from(self.is(at, Kind::Address) && address(self.at(at)) == sought)
        };
        at = behind_marks(at + again(at, &list));
        let page = self.at(at);
        if self.is(at, Kind::Address)
            && page.contains("/listinfo/")
            && page
                .rsplit('/')
                .next()
                .is_some_and(|name| letters(name) == letters(local))
        {
            return Some(at + 1 + again(at + 1, &address(page)));
        }
        let leave = ["To", "unsubscribe", "send", "an", "email", "to"];
        if !leave
            .iter()
            .enumerate()
            .all(|(offset, word)| self.at(at + offset) == *word)
        {
            return None;
        }
        at += leave.len();
        let leaves = format!("{local}-leave@{host}");
        (address(self.at(at)) == leaves).then(|| at + 1 + again(at + 1, &leaves))
    }
}

/// The words that a quote and the message it quotes have in common, by their
/// places in the two.
#[derive(Clone, Debug, Default)]
pub struct SameWords {
    pub quote: Vec<Range<usize>>,
    pub earlier: Vec<Range<usize>>,
    /// The quote begins with the earlier message's first words.
    pub from_start: bool,
    /// It goes on to the last ones.
    pub to_end: bool,
}

impl SameWords {
    /// The quote has all of the earlier message.
    pub fn is_whole(&self) -> bool {
        self.from_start && self.to_end
    }
}

/// The words of `own` from `start` on, if `earlier` has all of them one after
/// the other, from the start of a line to the end of one. `same_picture` says
/// whether two pictures are the same, by their numbers.
pub(super) fn same_words(
    own: &Words,
    start: usize,
    earlier: &Words,
    steps: &mut usize,
    same_picture: impl Fn(usize, usize) -> bool,
) -> Option<SameWords> {
    let first = own.from(start);
    let begin = (first..own.all.len()).find(|&index| own.is(index, Kind::Letters))?;
    let sought = own.at(begin);
    // Something else can stand before the first word of a line.
    let mut firsts = Vec::with_capacity(earlier.all.len());
    let mut first_word = "";
    for index in (0..earlier.all.len()).rev() {
        if earlier.is(index, Kind::Letters) {
            first_word = earlier.at(index);
        }
        firsts.push(first_word);
    }
    // The last lines of what is quoted most often are those that repeat.
    (0..earlier.all.len())
        .zip(firsts.into_iter().rev())
        .filter(|&(index, word)| earlier.all[index].begins_line && word == sought)
        .map(|(index, _)| index)
        .take(MOST_STARTS)
        .find_map(|index| follow(own, first, earlier, index, steps, &same_picture))
}

/// The same for one place in each.
fn follow(
    own: &Words,
    mut at: usize,
    earlier: &Words,
    mut there: usize,
    steps: &mut usize,
    same_picture: &impl Fn(usize, usize) -> bool,
) -> Option<SameWords> {
    // One in a line of its own can mean "more than".
    let marked = own.is_quote_mark(at);
    let mut same = SameWords {
        from_start: there == 0,
        ..SameWords::default()
    };
    while at < own.all.len() {
        *steps = steps.checked_add(1).filter(|&steps| steps < MOST_STEPS)?;
        let (word, other) = (&own.all[at], earlier.all.get(there));
        let is_same = other.is_some_and(|other| {
            word.kind == other.kind
                && match word.kind {
                    Kind::Picture => same_picture(
                        own.text.picture_at(word.place.start),
                        earlier.text.picture_at(other.place.start),
                    ),
                    Kind::Address => own.address(at) == earlier.address(there),
                    Kind::Letters | Kind::Signs => own.at(at) == earlier.at(there),
                }
        });
        if let Some(after) = own.after_footer(at) {
            at = after;
        } else if let Some(after) = earlier.after_footer(there) {
            there = after;
        } else if is_same {
            same.quote.push(word.place.clone());
            same.earlier.push(earlier.all[there].place.clone());
            (at, there) = (at + 1, there + 1);
        } else if marked && own.is_quote_mark(at)
            || word.kind == Kind::Address && earlier.knows_at(there, own.address(at))
        {
            at += 1;
        } else if earlier.can_be_left_out(there, own, at) {
            there += 1;
        } else {
            return None;
        }
    }
    loop {
        match earlier.after_footer(there) {
            Some(after) => there = after,
            None if earlier.can_be_left_out(there, own, at) => there += 1,
            None => break,
        }
    }
    let ends_line = earlier.all.get(there).is_none_or(|next| next.begins_line);
    same.to_end = there == earlier.all.len();
    (ends_line && !same.quote.is_empty()).then_some(same)
}
