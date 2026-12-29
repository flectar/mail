//! Whether a quote says nothing that the message it quotes doesn't say. Its
//! letters and numbers decide, and the signs that change what is said. Programs
//! change quotation marks, dashes and the marks of a list or of bold words. They
//! add addresses and take them out, and mailing lists put a footer below what
//! they send. Anything else that the quote has and the message hasn't is new.

use super::words::{ComparedText, PICTURE};
use crate::link_safety::unwrapped;
use std::borrow::Cow;
use std::ops::Range;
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
    /// It begins a line or a cell, or stands behind quote marks that do.
    begins_line: bool,
}

/// Signs that programs add, change or leave out beside letters. A question mark,
/// a full stop, a comma and brackets are none of them.
fn is_loose(c: char) -> bool {
    matches!(
        c,
        '"' | '\''
            | '`'
            | '*'
            | '-'
            | '/'
            | '<'
            | '>'
            | '['
            | ']'
            | '_'
            | '|'
            | '„'
            | '‚'
            | '«'
            | '»'
            | '‹'
            | '›'
            | '•'
            | '·'
    )
}

/// Whether one of those stands within a word or belongs to a number.
fn is_of_word(before: Option<char>, sign: char, after: Option<char>) -> bool {
    let letter = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    letter(after)
        && (letter(before)
            || matches!(sign, '-' | '<' | '>') && after.is_some_and(char::is_numeric))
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
    let written = text.text.as_str();
    let mut all = Vec::new();
    let mut from = 0;
    for piece in written.split(' ') {
        let place = from..from + piece.len();
        from = place.end + 1;
        if !is_address(piece) {
            add(&mut all, written, place);
            continue;
        }
        // Some programs write it right behind the words of its link.
        let edge = |c: char| matches!(c, '<' | '>' | '[' | ']' | '"');
        let mut at = place.start;
        for part in piece.split_inclusive(edge) {
            let inner = part.trim_end_matches(edge);
            let start = at + inner.len() - inner.trim_start_matches(is_loose).len();
            let end = at + inner.trim_end_matches(is_loose).len();
            if is_address(inner) && start < end {
                all.push(Word {
                    kind: Kind::Address,
                    place: start..end,
                    begins_line: false,
                });
            } else {
                add(&mut all, written, at..at + inner.len());
            }
            at += part.len();
        }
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

/// The words in a piece without white space or an address.
fn add(all: &mut Vec<Word>, text: &str, place: Range<usize>) {
    let piece = &text[place.clone()];
    let mut push = |kind, place| {
        all.push(Word {
            kind,
            place,
            begins_line: false,
        });
    };
    if !piece.is_empty() && piece.chars().all(is_loose) {
        push(Kind::Signs, place);
        return;
    }
    let mut start = None;
    let mut before = None;
    let mut chars = piece.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let at = place.start + at;
        let after = chars.peek().map(|&(_, c)| c);
        if c != PICTURE && (!is_loose(c) || is_of_word(before, c, after)) {
            start.get_or_insert(at);
        } else if let Some(start) = start.take() {
            push(Kind::Letters, start..at);
        }
        if c == PICTURE {
            push(Kind::Picture, at..at + c.len_utf8());
        }
        before = Some(c);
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

    /// Whether this address stands in the message or behind its words.
    pub(super) fn knows(&self, sought: &str) -> bool {
        let sought = address(sought);
        self.text.links.iter().any(|(_, link)| **link == *sought)
            || (0..self.all.len())
                .any(|index| self.is(index, Kind::Address) && address(self.at(index)) == sought)
    }

    /// Whether it stands beside this word, or behind the words there. Two
    /// addresses that changed places are no longer the same.
    fn knows_at(&self, index: usize, sought: &str) -> bool {
        let sought = address(sought);
        let beside = index.saturating_sub(1)..=index.min(self.all.len().saturating_sub(1));
        let (Some(first), Some(last)) =
            (self.all.get(*beside.start()), self.all.get(*beside.end()))
        else {
            return false;
        };
        let (from, to) = (first.place.start, last.place.end);
        let mut links = self.text.links.iter();
        links.any(|(link, page)| **page == *sought && link.start <= to && link.end >= from)
            || beside
                .into_iter()
                .any(|index| self.is(index, Kind::Address) && address(self.at(index)) == sought)
    }

    /// Whether signs begin a line there that mark it as quoted.
    pub(super) fn is_quote_mark(&self, index: usize) -> bool {
        self.is(index, Kind::Signs)
            && self.all[index].begins_line
            && self.at(index).chars().all(|c| c == '>')
    }

    /// Whether a sign begins a line there as it does before an item.
    pub(super) fn is_bullet(&self, index: usize) -> bool {
        self.is(index, Kind::Signs)
            && self.all[index].begins_line
            && self.at(index).chars().all(|c| "-*•·".contains(c))
    }

    /// Whether a quote says the same without this: a picture, the sign before
    /// an item, or an address that it has at its word `at` in another way.
    fn can_be_left_out(&self, index: usize, quote: &Self, at: usize) -> bool {
        self.all.get(index).is_some_and(|word| match word.kind {
            Kind::Address => quote.knows_at(at, self.at(index)),
            Kind::Picture => true,
            Kind::Signs => self.is_bullet(index),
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
    // The last lines of what is quoted most often are those that repeat.
    (0..earlier.all.len())
        .filter(|&index| earlier.all[index].begins_line)
        .filter(|&index| {
            // Something else can stand before its first word.
            (index..earlier.all.len())
                .find(|&index| earlier.is(index, Kind::Letters))
                .is_some_and(|index| earlier.at(index) == sought)
        })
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
                    Kind::Address => address(own.at(at)) == address(earlier.at(there)),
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
            || word.kind == Kind::Address && earlier.knows_at(there, own.at(at))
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
