//! How a contact's full name goes with its parts. Address books keep the
//! two apart (RFC 6350 sections 6.2.1 and 6.2.2, RFC 9553 section 2.2.1),
//! so an edited part is changed where the full name has it. A full name is
//! only split to suggest parts to someone who sees them before they are
//! saved.

use std::ops::Range;

use unicode_script::{Script, UnicodeScript};

use crate::models::ContactName;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Prefix,
    Given,
    Middle,
    Surname,
    SecondSurname,
    Suffix,
}

use Part::*;

/// The order of the parts in a name without one of its own, as Unicode's
/// name patterns have it (UTS 35 part 8).
const GIVEN_FIRST: [Part; 6] = [Prefix, Given, Middle, Surname, SecondSurname, Suffix];
const SURNAME_FIRST: [Part; 6] = [Prefix, Surname, SecondSurname, Given, Middle, Suffix];
/// Chinese, Japanese and Korean names have their title behind them.
const EAST_ASIAN: [Part; 6] = [Surname, SecondSurname, Given, Middle, Prefix, Suffix];

fn text(name: &ContactName, part: Part) -> &str {
    match part {
        Prefix => &name.prefix,
        Given => &name.given,
        Middle => &name.middle,
        Surname => &name.surname,
        SecondSurname => &name.second_surname,
        Suffix => &name.suffix,
    }
    .trim()
}

fn east_asian(ch: char) -> bool {
    // The prolonged sound mark belongs to no single script.
    ch == 'ー'
        || matches!(
            ch.script(),
            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul | Script::Bopomofo
        )
}

/// Whether a name is written in an East Asian script, which the first
/// letter of its surname, or else of its given name, tells (UTS 35 part 8,
/// "Derive the name locale").
fn east_asian_name(name: &ContactName) -> bool {
    [Surname, Given, SecondSurname, Middle, Prefix, Suffix]
        .into_iter()
        .flat_map(|part| text(name, part).chars())
        .find(|ch| {
            !matches!(
                ch.script(),
                Script::Common | Script::Inherited | Script::Unknown
            )
        })
        .is_some_and(east_asian)
}

fn is_separator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ',' | '،' | '、' | '，' | '・' | '·')
}

/// Whether a word goes on from `a` to `b`.
fn joined(a: Option<char>, b: Option<char>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    b.script() == Script::Inherited
        || (a.is_alphanumeric() && b.is_alphanumeric() && !east_asian(a) && !east_asian(b))
}

/// Whether the word goes on past a hyphen or an apostrophe, as in
/// "Jean-Luc".
fn hyphenated(mark: Option<char>, beyond: Option<char>) -> bool {
    mark.is_some_and(|ch| matches!(ch, '-' | '\u{2010}' | '\u{2011}' | '\'' | '\u{2019}'))
        && beyond.is_some_and(char::is_alphanumeric)
}

/// Where `full` has `wanted` as whole words, together with the point of an
/// abbreviation such as "Dr." that `wanted` leaves out.
fn whole_words(full: &str, start: usize, wanted: &str) -> Option<Range<usize>> {
    let end = start + wanted.len();
    let mut before = full[..start].chars().rev();
    let previous = before.next();
    let mut after = full[end..].chars();
    let next = after.next();
    let beyond = after.next();
    if joined(previous, wanted.chars().next())
        || hyphenated(previous, before.next())
        || joined(wanted.chars().next_back(), next)
        || hyphenated(next, beyond)
    {
        return None;
    }
    if next != Some('.') || wanted.ends_with('.') {
        return Some(start..end);
    }
    (!beyond.is_some_and(char::is_alphanumeric)).then_some(start..end + 1)
}

/// Where `full` has each part of the name, longest parts first, so that a
/// part inside another one isn't taken for it.
fn locate(full: &str, name: &ContactName) -> Vec<(Range<usize>, Part)> {
    let mut parts = GIVEN_FIRST
        .into_iter()
        .filter(|part| !text(name, *part).is_empty())
        .collect::<Vec<_>>();
    parts.sort_by_key(|part| std::cmp::Reverse(text(name, *part).chars().count()));
    let mut found = Vec::<(Range<usize>, Part)>::new();
    for part in parts {
        let wanted = text(name, part);
        // Suffixes may follow each other without a comma.
        let spaced = (part == Suffix).then(|| wanted.replace(", ", " "));
        let range = [Some(wanted), spaced.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|wanted| {
                full.match_indices(wanted)
                    .filter_map(|(start, _)| whole_words(full, start, wanted))
                    .find(|range| {
                        found
                            .iter()
                            .all(|(other, _)| range.end <= other.start || other.end <= range.start)
                    })
            });
        if let Some(range) = range {
            found.push((range, part));
        }
    }
    found.sort_by_key(|(range, _)| range.start);
    found
}

/// Whether a full name says something that the parts of the name don't.
pub fn says_more(full: &str, name: &ContactName) -> bool {
    let mut end = 0;
    for (range, _) in locate(full, name) {
        if !full[end..range.start].chars().all(is_separator) {
            return true;
        }
        end = range.end;
    }
    !full[end..].chars().all(is_separator)
}

/// The full name of a name with nothing but its parts.
pub fn full_name(name: &ContactName) -> String {
    follow("", &ContactName::default(), name)
}

/// The first and last name to suggest for someone whose name is only known
/// as a whole: of exactly two words of letters, in the order of their script.
/// Whoever saves the contact sees them first. Anything else, such as a title
/// or an initial with its point, gives no suggestion, and neither do two
/// words in katakana, which writes foreign names with the first name first.
pub fn suggest(full: &str) -> Option<ContactName> {
    // Vowel signs and other marks belong to the letters of their script.
    let in_word = |ch: char| {
        ch.is_alphabetic()
            || (!ch.is_numeric() && !matches!(ch.script(), Script::Common | Script::Unknown))
    };
    let (first, last) = full.trim().split_once(' ')?;
    let is_word = |word: &str| {
        word.split(['-', '\u{2010}', '\u{2011}', '\'', '\u{2019}'])
            .all(|part| part.starts_with(char::is_alphabetic) && part.chars().all(in_word))
    };
    if !is_word(first) || !is_word(last) {
        return None;
    }
    let katakana = |ch: char| ch == 'ー' || ch.script() == Script::Katakana;
    if first.chars().chain(last.chars()).all(katakana) {
        return None;
    }
    let (given, surname) = if first.starts_with(east_asian) {
        (last, first)
    } else {
        (first, last)
    };
    Some(ContactName {
        given: given.to_owned(),
        surname: surname.to_owned(),
        ..Default::default()
    })
}

#[derive(Debug, PartialEq)]
enum Piece {
    Text(String),
    Part(Part, String),
}

fn separator(before: &str, after: &str, suffix: bool) -> &'static str {
    match (before.chars().next_back(), after.chars().next()) {
        (Some(a), Some(b)) if east_asian(a) && east_asian(b) => "",
        _ if suffix => ", ",
        _ => " ",
    }
}

/// The full name after an edit of its parts from `old` to `new`. Each part
/// changes in the place where the full name has it, so its order and
/// whatever else it says stay. A part it doesn't show changes nothing, and
/// neither do the parts of a full name that shows none of them.
pub fn follow(full: &str, old: &ContactName, new: &ContactName) -> String {
    if GIVEN_FIRST
        .into_iter()
        .all(|part| text(old, part) == text(new, part))
    {
        return full.to_owned();
    }
    let full = full.trim();
    let found = locate(full, old);
    if found.is_empty() && !full.is_empty() {
        return full.to_owned();
    }
    let mut pieces = Vec::new();
    let mut end = 0;
    for (range, part) in &found {
        if range.start > end {
            pieces.push(Piece::Text(full[end..range.start].to_owned()));
        }
        pieces.push(Piece::Part(*part, full[range.clone()].to_owned()));
        end = range.end;
    }
    if end < full.len() {
        pieces.push(Piece::Text(full[end..].to_owned()));
    }

    let place = |part| found.iter().position(|(_, other)| *other == part);
    let east_asian_name = east_asian_name(new);
    let order = match (place(Surname), place(Given)) {
        (Some(surname), Some(given)) if given < surname => GIVEN_FIRST,
        (Some(_), Some(_)) if !east_asian_name => SURNAME_FIRST,
        _ if east_asian_name => EAST_ASIAN,
        _ => GIVEN_FIRST,
    };
    // Added parts go in before removed ones leave, which show their place.
    for (rank, part) in order.into_iter().enumerate() {
        let value = text(new, part);
        if value.is_empty() || !text(old, part).is_empty() {
            continue;
        }
        let rank_of = |piece: &Piece| match piece {
            Piece::Part(part, _) => order.iter().position(|other| other == part),
            Piece::Text(_) => None,
        };
        let added = Piece::Part(part, value.to_owned());
        let before = pieces
            .iter()
            .rposition(|piece| rank_of(piece).is_some_and(|other| other < rank));
        let after = pieces.iter().position(|piece| rank_of(piece).is_some());
        match (before, after) {
            (Some(index), _) => {
                let Piece::Part(_, previous) = &pieces[index] else {
                    continue;
                };
                let between = separator(previous, value, part == Suffix);
                pieces.splice(
                    index + 1..index + 1,
                    [Piece::Text(between.to_owned()), added],
                );
            }
            (None, Some(index)) => {
                let Piece::Part(next, following) = &pieces[index] else {
                    continue;
                };
                let between = separator(value, following, *next == Suffix);
                pieces.splice(index..index, [added, Piece::Text(between.to_owned())]);
            }
            (None, None) => pieces.push(added),
        }
    }
    for part in GIVEN_FIRST {
        let (before, after) = (text(old, part), text(new, part));
        if before == after || before.is_empty() {
            continue;
        }
        let Some(index) = pieces
            .iter()
            .position(|piece| matches!(piece, Piece::Part(other, _) if *other == part))
        else {
            continue;
        };
        if after.is_empty() {
            remove(&mut pieces, index);
        } else {
            pieces[index] = Piece::Part(part, after.to_owned());
        }
    }
    let name = pieces
        .into_iter()
        .map(|piece| match piece {
            Piece::Text(text) | Piece::Part(_, text) => text,
        })
        .collect::<String>()
        .trim()
        .to_owned();
    if name.is_empty() {
        full_name(new)
    } else {
        name
    }
}

/// Take out a part along with what separated it from its neighbor: the
/// separator behind it, or the one before it when it was the last part or
/// a comma comes next, as in "Ada King, PhD".
fn remove(pieces: &mut Vec<Piece>, index: usize) {
    pieces.remove(index);
    let previous = index.checked_sub(1).filter(
        |&previous| matches!(&pieces[previous], Piece::Text(text) if text.ends_with(is_separator)),
    );
    let next = pieces.get(index).and_then(|piece| match piece {
        Piece::Text(text) if text.starts_with(is_separator) => Some(text),
        _ => None,
    });
    let take_previous = match next {
        Some(next) => previous.is_some() && !next.starts_with(char::is_whitespace),
        None => true,
    };
    if take_previous {
        if let Some(previous) = previous
            && let Piece::Text(text) = &mut pieces[previous]
        {
            text.truncate(text.trim_end_matches(is_separator).len());
        }
    } else if let Some(Piece::Text(text)) = pieces.get_mut(index) {
        *text = text.trim_start_matches(is_separator).to_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(parts: [&str; 6]) -> ContactName {
        let [prefix, given, middle, surname, second_surname, suffix] = parts.map(str::to_owned);
        ContactName {
            prefix,
            given,
            middle,
            surname,
            second_surname,
            suffix,
        }
    }

    #[test]
    fn a_new_name_is_put_together_in_the_order_of_its_script() {
        for (parts, full) in [
            (["", "Anna", "", "Beck", "", ""], "Anna Beck"),
            (
                ["Dr.", "Anna", "Maria", "Beck", "Ruiz", "Jr."],
                "Dr. Anna Maria Beck Ruiz, Jr.",
            ),
            (["", "", "", "Beck", "", ""], "Beck"),
            (["", "駿", "", "宮崎", "", ""], "宮崎駿"),
            (["", "민준", "", "김", "", ""], "김민준"),
            (["先生", "伟", "", "王", "", ""], "王伟先生"),
            (["", "Анна", "", "Каренина", "", ""], "Анна Каренина"),
            // Letters of two scripts: the surname tells.
            (["", "Anna", "", "王", "", ""], "王 Anna"),
            ([""; 6], ""),
        ] {
            assert_eq!(full_name(&name(parts)), full);
        }
    }

    #[test]
    fn an_edited_part_changes_where_the_full_name_has_it() {
        let ada = ["", "Ada", "", "Lovelace", "", ""];
        for (full, old, new, expected) in [
            (
                "Ada Lovelace",
                ada,
                ["", "Ada", "", "King", "", ""],
                "Ada King",
            ),
            (
                "Lovelace, Ada (Work)",
                ada,
                ["", "Ada", "", "King", "", ""],
                "King, Ada (Work)",
            ),
            (
                "Lovelace, Ada",
                ada,
                ["", "Ada", "Augusta", "Lovelace", "", ""],
                "Lovelace, Ada Augusta",
            ),
            (
                "Ada Lovelace (Work)",
                ada,
                ["", "Ada", "", "", "", ""],
                "Ada (Work)",
            ),
            ("Lovelace, Ada", ada, ["", "Ada", "", "", "", ""], "Ada"),
            (
                "Ada Lovelace",
                ada,
                ["Dr.", "Ada", "", "Lovelace", "", "PhD"],
                "Dr. Ada Lovelace, PhD",
            ),
            (
                "Ada Lovelace, PhD",
                ["", "Ada", "", "Lovelace", "", "PhD"],
                ["", "Ada", "", "", "", "PhD"],
                "Ada, PhD",
            ),
            (
                "Ada Lovelace PhD Jr.",
                ["", "Ada", "", "Lovelace", "", "PhD, Jr."],
                ["", "Ada", "", "Lovelace", "", ""],
                "Ada Lovelace",
            ),
            // The whole name in the first name's place, put right.
            (
                "Ada Lovelace",
                ["", "Ada Lovelace", "", "", "", ""],
                ada,
                "Ada Lovelace",
            ),
            (
                "Dr. Ada Lovelace",
                ["", "Dr. Ada Lovelace", "", "", "", ""],
                ["Dr.", "Ada", "", "Lovelace", "", ""],
                "Dr. Ada Lovelace",
            ),
            // From one field to the other.
            (
                "Lovelace",
                ["", "Lovelace", "", "", "", ""],
                ["", "", "", "Lovelace", "", ""],
                "Lovelace",
            ),
            (
                "アルベルト・アインシュタイン",
                ["", "アルベルト", "", "アインシュタイン", "", ""],
                ["", "エルザ", "", "アインシュタイン", "", ""],
                "エルザ・アインシュタイン",
            ),
            (
                "宮崎駿",
                ["", "駿", "", "宮崎", "", ""],
                ["", "吾朗", "", "宮崎", "", ""],
                "宮崎吾朗",
            ),
            // A part that is only the start of a word isn't there.
            (
                "Annabel Beck",
                ["", "Anna", "", "Beck", "", ""],
                ["", "Eva", "", "Beck", "", ""],
                "Annabel Beck",
            ),
            // The full name has a nickname or a company instead.
            (
                "The Countess",
                ada,
                ["", "Ada", "", "King", "", ""],
                "The Countess",
            ),
            ("", ada, ["", "Ada", "", "King", "", ""], "Ada King"),
            // Nor is one that is half of a word.
            (
                "Jean-Luc Picard",
                ["", "Jean", "Luc", "Picard", "", ""],
                ["", "Jean", "", "Picard", "", ""],
                "Jean-Luc Picard",
            ),
            (
                "Ada O'Brien",
                ["", "Ada", "", "Brien", "", ""],
                ["", "Ada", "", "King", "", ""],
                "Ada O'Brien",
            ),
            // An abbreviation takes its point along.
            (
                "Dr. Ada Lovelace",
                ["Dr", "Ada", "", "Lovelace", "", ""],
                ada,
                "Ada Lovelace",
            ),
            (
                "Ada Lovelace Jr.",
                ["", "Ada", "", "Lovelace", "", "Jr"],
                ["", "Ada", "", "King", "", "Jr"],
                "Ada King Jr.",
            ),
            (
                "J.R.R. Tolkien",
                ["", "J", "", "Tolkien", "", ""],
                ["", "", "", "Tolkien", "", ""],
                "J.R.R. Tolkien",
            ),
        ] {
            assert_eq!(
                follow(full, &name(old), &name(new)),
                expected,
                "{full}: {old:?} to {new:?}"
            );
        }
        // Nothing changed, not even the spaces around it.
        assert_eq!(follow(" Ada ", &name(ada), &name(ada)), " Ada ");
    }

    #[test]
    fn two_words_suggest_a_first_and_a_last_name() {
        for (full, given, surname) in [
            ("Anna Beck", "Anna", "Beck"),
            (" Jean-Luc O'Brien ", "Jean-Luc", "O'Brien"),
            ("Seán O\u{2019}Brien", "Seán", "O\u{2019}Brien"),
            ("Jean\u{2010}Luc Müller", "Jean\u{2010}Luc", "Müller"),
            ("Анна Каренина", "Анна", "Каренина"),
            ("आर्या शर्मा", "आर्या", "शर्मा"),
            ("王 小明", "小明", "王"),
            ("김 민준", "민준", "김"),
        ] {
            let suggested = suggest(full).unwrap_or_else(|| panic!("{full}"));
            assert_eq!(suggested, name(["", given, "", surname, "", ""]), "{full}");
        }
        for full in [
            "",
            "Ada",
            "Ada King Lovelace",
            "Beck, Anna",
            "Anna  Beck",
            "Studio 54",
            "Anna Beck2",
            "Anna @home",
            "anna@example.com Beck",
            "Beck & Söhne",
            "Beck &",
            "Dr. Smith",
            "J. Smith",
            "Anna B.",
            "Anna -Beck",
            "Anna Beck-",
            "'Anna Beck'",
            "宮崎駿",
            "エルザ アインシュタイン",
            "マリー キュリー",
        ] {
            assert_eq!(suggest(full), None, "{full}");
        }
    }

    #[test]
    fn a_full_name_says_more_than_its_parts() {
        let ada = name(["", "Ada", "", "Lovelace", "", ""]);
        assert!(!says_more("Ada Lovelace", &ada));
        assert!(!says_more("Lovelace, Ada", &ada));
        assert!(!says_more("", &ada));
        assert!(!says_more(
            "Dr. Ada Lovelace",
            &name(["Dr", "Ada", "", "Lovelace", "", ""])
        ));
        assert!(says_more("Ada Lovelace (Work)", &ada));
        assert!(says_more("The Countess", &ada));
        assert!(says_more("Acme", &ContactName::default()));
        assert!(!says_more("宮崎駿", &name(["", "駿", "", "宮崎", "", ""])));
    }
}
