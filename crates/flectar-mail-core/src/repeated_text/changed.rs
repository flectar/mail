//! How a quote compares with an earlier message that it doesn't just repeat.
//! It can be that message with changes, as programs, filters and people make
//! them, or a message that isn't here. Where someone may have written between
//! its lines it is neither, and stays open.

use super::same::{Kind, Words, ends_sentence, is_bracket};
use std::collections::HashSet;
use std::ops::Range;

/// Longer texts aren't compared word by word. The table for it takes two bytes
/// for each pair of words.
const MOST_PAIRS: usize = 4_000_000;
/// More new words than this in a row, in a line that is repeated otherwise,
/// can be an answer.
const MOST_NEW: usize = 3;
/// Two messages with so many words in a row in common, or with a whole line of
/// at least the second number, have to do with each other. A few words that
/// come up in both say nothing.
const SAME_WORDS: usize = 8;
const SAME_LINE: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Likeness {
    /// The quote is the message, with changes in its lines or something above.
    Changed,
    /// They have nothing in common.
    Unlike,
    /// Anything else, as where answers stand between the lines.
    Mixed,
}

/// A word of a message that counts here.
struct Counted<'a> {
    /// The number of its line. In plain text that is a line as it is written.
    line: usize,
    word: &'a str,
    place: usize,
    /// Someone can have written an answer in front of it, as a line begins
    /// there, or it stands behind a sentence or an address.
    after_end: bool,
}

/// Whether this rules off what follows: one sign, three times or more.
fn is_long_rule(word: &str) -> bool {
    let first = word.chars().next();
    word.chars().count() >= 3 && word.chars().all(|sign| Some(sign) == first)
}

/// The words of a message that count here, without the addresses that the
/// `other` one has too. Programs add those and take them out.
fn lines<'a>(words: &Words<'a>, start: usize, other: &HashSet<&str>) -> Vec<Counted<'a>> {
    let (mut all, mut line, mut after_end) = (Vec::new(), 0, true);
    let mut index = words.from(start);
    let mut written = words.written_lines().iter().peekable();
    while index < words.len() {
        if let Some(after) = words.after_footer(index) {
            index = after;
            continue;
        }
        let place = words.place(index);
        let mut begins = words.begins_line(index);
        while written.next_if(|&&start| start <= place).is_some() {
            begins = true;
        }
        line += usize::from(begins);
        after_end |= begins;
        let address = words.address(index);
        let is_address = words.is(index, Kind::Address);
        let passes = is_address && other.contains(address)
            || words.is_quote_mark(index)
            || begins && words.is_rule(index) && {
                // Alone in its line, one sign can be an answer.
                let next = words.place(index + 1);
                let goes_on = index + 1 < words.len()
                    && !words.begins_line(index + 1)
                    && written.peek().is_none_or(|&&start| start > next);
                goes_on || is_long_rule(words.at(index))
            };
        if !passes {
            let word = if is_address { address } else { words.at(index) };
            all.push(Counted {
                line,
                word,
                place,
                after_end,
            });
        }
        if is_address {
            after_end = true;
        } else if let Some(ends) = ends_sentence(words.at(index)) {
            after_end = ends;
        }
        index += 1;
    }
    all
}

/// Where `earlier` has the words that `quote` has in common with it, in the
/// same order. None where that takes too much.
fn in_common(quote: &[&str], earlier: &[&str]) -> Option<Vec<Option<usize>>> {
    let first = quote
        .iter()
        .zip(earlier)
        .take_while(|(a, b)| a == b)
        .count();
    let (rest, others) = (&quote[first..], &earlier[first..]);
    let ends = rest.iter().rev().zip(others.iter().rev());
    let last = ends.take_while(|(a, b)| a == b).count();
    let (rest, others) = (&rest[..rest.len() - last], &others[..others.len() - last]);
    let width = others.len() + 1;
    let pairs = (rest.len() + 1).checked_mul(width)?;
    if pairs > MOST_PAIRS || rest.len().min(others.len()) > usize::from(u16::MAX) {
        return None;
    }
    let mut table = vec![0u16; pairs];
    for (row, word) in rest.iter().enumerate().rev() {
        for (column, other) in others.iter().enumerate().rev() {
            table[row * width + column] = if word == other {
                table[(row + 1) * width + column + 1] + 1
            } else {
                table[(row + 1) * width + column].max(table[row * width + column + 1])
            };
        }
    }
    let behind = earlier.len() - last;
    let mut common: Vec<_> = (0..first)
        .chain(first..first + rest.len())
        .chain(behind..earlier.len())
        .map(Some)
        .collect();
    let mut column = 0;
    for (row, word) in rest.iter().enumerate() {
        // The next place of the word that loses none of those after it.
        let most = table[row * width + column];
        while column < others.len() && table[row * width + column + 1] == most {
            column += 1;
        }
        let found =
            others.get(column) == Some(word) && most == table[(row + 1) * width + column + 1] + 1;
        common[first + row] = found.then_some(first + column);
        column += usize::from(found);
    }
    Some(common)
}

/// Whether the two have a line in common that hardly comes up by chance.
fn share_a_line(quote: &[Counted], earlier: &[&str]) -> bool {
    let sets: Vec<HashSet<_>> = (SAME_LINE..=SAME_WORDS)
        .map(|count| earlier.windows(count).collect())
        .collect();
    quote.chunk_by(|one, two| one.line == two.line).any(|line| {
        let line: Vec<&str> = line.iter().map(|counted| counted.word).collect();
        let count = line.len().min(SAME_WORDS);
        count >= SAME_LINE
            && line
                .windows(count)
                .any(|words| sets[count - SAME_LINE].contains(words))
    })
}

/// Where the message has what stands around a line of the quote: the last of
/// its words above the line, and the first one below.
struct Around {
    above: Option<usize>,
    below: Option<usize>,
}

/// Whether the new words `run` of a line can be an answer. They stand for none
/// of the message's words, and someone can have written them there: at the
/// front of the line, at its end, or behind a sentence or an address. `found`
/// tells where the message has the words of the line.
fn is_answer(
    line: &[Counted],
    found: &[Option<usize>],
    run: &Range<usize>,
    around: &Around,
    others: &[Counted],
) -> bool {
    let last = run.start.checked_sub(1).and_then(|last| found[last]);
    let next = found.get(run.end).copied().flatten();
    let from = last.or(around.above).map_or(0, |last| last + 1);
    let to = next.or(around.below).unwrap_or(others.len());
    // What is missing in other lines wasn't replaced here.
    let is_beside = |word: &Counted| {
        [last, next]
            .into_iter()
            .flatten()
            .any(|at| others[at].line == word.line)
    };
    let missing = others[from..to].iter().filter(|word| is_beside(word));
    let missing = missing.count();
    let new = &line[run.clone()];
    let can_answer = |word: &Counted| !is_bracket(word.word);
    if !new.iter().any(can_answer) {
        return false;
    }
    // An answer can begin with the words that stand behind it. Then the first
    // ones were taken for the message's.
    let moved = (0..run.start)
        .rev()
        .take_while(|&at| found[at].is_some() && line[at].word == line[at + run.len()].word);
    let mut starts = std::iter::once(run.start).chain(moved);
    let can_stand = run.end == line.len() || starts.any(|at| line[at].after_end);
    // Behind a word that was replaced, too.
    missing == 0 && can_stand
        || new.len() > missing
            && new[1..]
                .iter()
                .any(|word| word.after_end && can_answer(word))
}

/// What the quote that begins at `start` in `own` is beside `earlier`.
pub(super) fn likeness(own: &Words, start: usize, earlier: &Words) -> Likeness {
    let quote = lines(own, start, &earlier.addresses(0));
    let others = lines(earlier, 0, &own.addresses(start));
    let [words, other_words] =
        [&quote, &others].map(|all| all.iter().map(|word| word.word).collect::<Vec<_>>());
    let Some(common) = in_common(&words, &other_words) else {
        return Likeness::Mixed;
    };
    let count = common.iter().flatten().count();
    if count * 2 < words.len() {
        let is_part =
            count >= SAME_LINE && count * 2 >= others.len() || share_a_line(&quote, &other_words);
        return if is_part {
            Likeness::Mixed
        } else {
            Likeness::Unlike
        };
    }
    // The next word that the message has, from each on.
    let mut next = None;
    let mut below: Vec<_> = common
        .iter()
        .rev()
        .map(|&found| {
            next = found.or(next);
            next
        })
        .collect();
    below.reverse();
    // Above the message there is only what programs write there, as anything
    // else can be an answer.
    let mut begun = false;
    let (mut at, mut above_line) = (0, None);
    for line in quote.chunk_by(|one, two| one.line == two.line) {
        let found = &common[at..at + line.len()];
        at += line.len();
        let around = Around {
            above: above_line,
            below: below.get(at).copied().flatten(),
        };
        above_line = found.iter().rev().find_map(|&found| found).or(above_line);
        let known = found.iter().flatten().count();
        let is_new = known * 2 < line.len();
        let mut end = 0;
        let mut runs = found.chunk_by(|one, two| one.is_some() == two.is_some());
        let answers = runs.any(|run| {
            let run = end..end + run.len();
            end = run.end;
            found[run.start].is_none()
                && (run.len() > MOST_NEW || is_answer(line, found, &run, &around, &others))
        });
        let is_open = if is_new {
            begun || !own.is_above_message(line[0].place)
        } else {
            answers
        };
        if is_open {
            return Likeness::Mixed;
        }
        begun |= !is_new;
    }
    if words.is_empty() {
        Likeness::Mixed
    } else {
        Likeness::Changed
    }
}
