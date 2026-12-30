//! How a quote compares with an earlier message that it doesn't just repeat.
//! It can be that message with changes, as programs, filters and people make
//! them, or a message that isn't here. Where someone may have written between
//! its lines it is neither, and stays open.

use super::same::{Kind, Words};
use std::collections::HashSet;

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
}

/// The words of a message that count here. `known` has the addresses that are
/// no news.
fn lines<'a>(words: &Words<'a>, start: usize, known: Option<&HashSet<&str>>) -> Vec<Counted<'a>> {
    let (mut all, mut line) = (Vec::new(), 0);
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
        let address = words.address(index);
        let is_address = words.is(index, Kind::Address);
        let passes = is_address && known.is_some_and(|known| known.contains(address))
            || words.is_quote_mark(index)
            || begins && words.is_rule(index);
        if !passes {
            let word = if is_address { address } else { words.at(index) };
            all.push(Counted { line, word, place });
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
    let sets = [SAME_LINE, SAME_WORDS].map(|count| earlier.windows(count).collect::<HashSet<_>>());
    quote.chunk_by(|one, two| one.line == two.line).any(|line| {
        let line: Vec<&str> = line.iter().map(|counted| counted.word).collect();
        if line.len() < SAME_WORDS {
            line.len() >= SAME_LINE
                && sets[0].contains(&line[..SAME_LINE])
                && earlier.windows(line.len()).any(|words| words == line)
        } else {
            line.windows(SAME_WORDS)
                .any(|words| sets[1].contains(words))
        }
    })
}

/// Whether a line, of whose words `found` tells where the message has them,
/// ends with words that stand for none of the message's. `next` is where the
/// message goes on in the quote's next line.
fn ends_with_more(found: &[Option<usize>], next: Option<usize>, others: &[Counted]) -> bool {
    let last = found.iter().rev().find_map(|&found| found);
    let (Some(None), Some(last)) = (found.last(), last) else {
        return false;
    };
    let replaced = last + 1;
    next == Some(replaced)
        || others
            .get(replaced)
            .is_none_or(|word| word.line != others[last].line)
}

/// What the quote that begins at `start` in `own` is beside `earlier`.
pub(super) fn likeness(own: &Words, start: usize, earlier: &Words) -> Likeness {
    let quote = lines(own, start, Some(&earlier.addresses()));
    let others = lines(earlier, 0, None);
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
    // Answers stand below what they answer or behind it. Above the message
    // there is only what programs write there, as anything else can be one.
    let mut begun = false;
    let mut at = 0;
    for line in quote.chunk_by(|one, two| one.line == two.line) {
        let found = &common[at..at + line.len()];
        at += line.len();
        let next = common[at..].iter().find_map(|&found| found);
        let known = found.iter().flatten().count();
        let is_new = known * 2 < line.len();
        let answers = found
            .chunk_by(|one, two| one.is_some() == two.is_some())
            .any(|run| run[0].is_none() && run.len() > MOST_NEW)
            || ends_with_more(found, next, &others);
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
