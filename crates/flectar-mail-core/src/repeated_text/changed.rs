//! How a quote compares with an earlier message that it doesn't just repeat.
//! It can be that message with changes, as programs, filters and people make
//! them, or a message that isn't here. Where someone may have written between
//! its lines it is neither, and stays open.

use super::same::{Kind, Words, address};
use std::borrow::Cow;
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

/// The words of a message that count here, with the number of their lines.
/// `known` has the addresses that are no news.
fn lines<'a>(words: &Words<'a>, start: usize, known: Option<&Words>) -> Vec<(usize, Cow<'a, str>)> {
    let (mut all, mut line) = (Vec::new(), 0);
    let mut index = words.from(start);
    while index < words.len() {
        if let Some(after) = words.after_footer(index) {
            index = after;
            continue;
        }
        let word = words.at(index);
        line += usize::from(words.begins_line(index));
        let is_address = words.is(index, Kind::Address);
        let passes = is_address && known.is_some_and(|known| known.knows(word))
            || words.is_quote_mark(index)
            || words.is_bullet(index);
        if !passes {
            all.push((
                line,
                if is_address {
                    address(word)
                } else {
                    word.into()
                },
            ));
        }
        index += 1;
    }
    all
}

/// Which of the words `quote` has in common with `earlier`, in the same order.
/// None where that takes too much.
fn in_common(quote: &[&str], earlier: &[&str]) -> Option<Vec<bool>> {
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
    let mut common = vec![true; quote.len()];
    let mut column = 0;
    for (row, word) in rest.iter().enumerate() {
        // The next place of the word that loses none of those after it.
        let most = table[row * width + column];
        while column < others.len() && table[row * width + column + 1] == most {
            column += 1;
        }
        let found =
            others.get(column) == Some(word) && most == table[(row + 1) * width + column + 1] + 1;
        common[first + row] = found;
        column += usize::from(found);
    }
    Some(common)
}

/// Whether the two have a line in common that hardly comes up by chance.
fn share_a_line(quote: &[(usize, Cow<str>)], earlier: &[&str]) -> bool {
    let sets = [SAME_LINE, SAME_WORDS].map(|count| earlier.windows(count).collect::<HashSet<_>>());
    quote.chunk_by(|one, two| one.0 == two.0).any(|line| {
        let line: Vec<&str> = line.iter().map(|(_, word)| &**word).collect();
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

/// What the quote that begins at `start` in `own` is beside `earlier`.
pub(super) fn likeness(own: &Words, start: usize, earlier: &Words) -> Likeness {
    let quote = lines(own, start, Some(earlier));
    let others = lines(earlier, 0, None);
    let others: Vec<&str> = others.iter().map(|(_, word)| &**word).collect();
    let words: Vec<&str> = quote.iter().map(|(_, word)| &**word).collect();
    let Some(common) = in_common(&words, &others) else {
        return Likeness::Mixed;
    };
    let count = common.iter().filter(|&&found| found).count();
    if count * 2 < words.len() {
        let is_part =
            count >= SAME_LINE && count * 2 >= others.len() || share_a_line(&quote, &others);
        return if is_part {
            Likeness::Mixed
        } else {
            Likeness::Unlike
        };
    }
    // Something above can be a program's note, and answers stand below what
    // they answer.
    let mut begun = false;
    let mut at = 0;
    for line in quote.chunk_by(|one, two| one.0 == two.0) {
        let found = &common[at..at + line.len()];
        at += line.len();
        let known = found.iter().filter(|&&found| found).count();
        let is_new = known * 2 < line.len();
        let answers = found
            .chunk_by(|one, two| one == two)
            .any(|run| !run[0] && run.len() > MOST_NEW);
        if begun && is_new || !is_new && answers {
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
