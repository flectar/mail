//! Finding words in a text, the same in an open message as in one being written.

use std::ops::Range;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory as _};
use unicode_segmentation::GraphemeCursor;

/// What to look for, in either case.
#[derive(Default)]
pub(crate) struct Sought(String);

impl Sought {
    pub(crate) fn new(words: &str) -> Self {
        let mut folded = String::new();
        words.chars().for_each(|c| fold_onto(&mut folded, c));
        Self(folded)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// `c` without its case, as Unicode folds it (`CaseFolding.txt`): ß is ss, and ς is σ. The
/// Turkish İ is an i for everyone, and ı stays a letter of its own.
fn fold_onto(folded: &mut String, c: char) {
    match c {
        'İ' => folded.push('i'),
        'ı' => folded.push(c),
        _ => folded.extend(
            c.to_lowercase()
                .flat_map(char::to_uppercase)
                .flat_map(char::to_lowercase),
        ),
    }
}

/// The places in `text` that say `sought`, in order. `chars` are the characters of `text` to
/// look at, each with its byte in it. A place has whole characters only: the e of an é made of
/// two is none, and neither is one s of ß. With `before_marks` it can leave out the marks
/// of its last letter: लड़क is in लड़का, and cafe in a café made that way.
pub(crate) fn places<'a>(
    text: &'a str,
    chars: impl Iterator<Item = (usize, char)>,
    sought: &'a Sought,
    before_marks: bool,
) -> impl Iterator<Item = Range<usize>> {
    let mut folded = String::new();
    // The byte in `text` that each byte of `folded` comes from.
    let mut origins = Vec::new();
    if !sought.is_empty() {
        for (at, c) in chars {
            fold_onto(&mut folded, c);
            origins.resize(folded.len(), at);
        }
    }
    let mut from = 0;
    std::iter::from_fn(move || {
        if sought.is_empty() {
            return None;
        }
        loop {
            let start = from + folded[from..].find(&sought.0)?;
            let end = start + sought.0.len();
            let last = origins[end - 1];
            let place = origins[start]..after_vowel_marks(text, text.ceil_char_boundary(last + 1));
            let is_whole = (start == 0 || origins[start - 1] != origins[start])
                && origins.get(end) != Some(&last)
                && is_boundary(text, place.start)
                && (is_boundary(text, place.end)
                    || before_marks && text[place.end..].starts_with(is_letter_mark));
            if is_whole {
                from = end;
                return Some(place);
            }
            from = folded.ceil_char_boundary(start + 1);
        }
    })
}

fn is_boundary(text: &str, at: usize) -> bool {
    GraphemeCursor::new(at, text.len(), true)
        .is_boundary(text, 0)
        .unwrap_or(true)
}

/// Hebrew and Arabic are mostly written without their vowels, which go with the letter before
/// them where they are.
fn after_vowel_marks(text: &str, at: usize) -> usize {
    let marks = text[at..].chars().take_while(|c| {
        matches!(c, '\u{591}'..='\u{5bd}' | '\u{5bf}' | '\u{5c1}' | '\u{5c2}' | '\u{5c4}'
            | '\u{5c5}' | '\u{5c7}' | '\u{64b}'..='\u{652}' | '\u{670}')
    });
    at + marks.map(char::len_utf8).sum::<usize>()
}

/// Whether `c` belongs to the letter before it, as an accent or the vowels of Hindi and Thai
/// do. Not what makes an emoji of the character before it.
fn is_letter_mark(c: char) -> bool {
    match c {
        '\u{fe0e}' | '\u{fe0f}' | '\u{20e3}' => false,
        // The Thai and the Lao am are such vowels, and letters to Unicode.
        '\u{e33}' | '\u{eb3}' => true,
        _ => c.general_category_group() == GeneralCategoryGroup::Mark,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'a>(text: &'a str, words: &str) -> Vec<&'a str> {
        found_with(text, words, false)
    }

    fn found_with<'a>(text: &'a str, words: &str, before_marks: bool) -> Vec<&'a str> {
        let sought = Sought::new(words);
        places(text, text.char_indices(), &sought, before_marks)
            .map(|place| &text[place])
            .collect()
    }

    #[test]
    fn case_is_ignored_in_every_script() {
        assert_eq!(found("Été and ÉTÉ, étage", "été"), ["Été", "ÉTÉ"]);
        assert_eq!(found("Straße, STRASSE", "strasse"), ["Straße", "STRASSE"]);
        assert_eq!(found("strasse, STRAẞE", "Straße"), ["strasse", "STRAẞE"]);
        assert_eq!(found("ΟΔΟΣ, οδός, οδος", "οδος"), ["ΟΔΟΣ", "οδος"]);
        assert_eq!(found("İzmir, izmir, IZMIR", "izmir").len(), 3);
        assert_eq!(found("ılık, ilik", "ı"), ["ı", "ı"]);
        assert_eq!(found("ılık, ilik", "I"), ["i", "i"]);
        assert_eq!(found("メール", "メ"), ["メ"]);
        assert!(found("anything", "").is_empty());
    }

    #[test]
    fn a_place_has_whole_characters_only() {
        assert_eq!(found("cafe\u{301} e", "e"), ["e"]);
        assert_eq!(found("cafe\u{301}", "CAFE\u{301}"), ["cafe\u{301}"]);
        assert!(found("cafe\u{301}", "\u{301}").is_empty());
        assert!(found("Fuß", "s").is_empty());
        assert_eq!(found("ßs", "s"), ["s"]);
        assert!(found("👩\u{200d}💻", "👩").is_empty());
        assert_eq!(found("👩\u{200d}💻👩", "👩"), ["👩"]);
        assert_eq!(found("aaaa", "aa"), ["aa", "aa"]);
    }

    #[test]
    fn vowel_marks_at_the_end_of_a_word_go_with_it() {
        assert_eq!(found("كتابٌ", "كتاب"), ["كتابٌ"]);
        assert_eq!(found("שלוםָ", "שלום"), ["שלוםָ"]);
    }

    #[test]
    fn a_place_can_end_before_the_marks_of_its_last_letter() {
        for (text, words, count) in [
            // Hindi: vowels, a nasal sign, and the sign for no vowel.
            ("लड़का, लड़के, लड़की", "लड़क", 3),
            ("लड़कों", "लड़को", 1),
            ("क्या", "क", 1),
            // Thai: a vowel above, below and beside the letter, and a tone mark.
            ("กิน กุ้ง กำ", "ก", 3),
            ("กุ้ง", "กุ", 1),
            ("cafe\u{301}", "cafe", 1),
        ] {
            assert_eq!(found_with(text, words, true), vec![words; count]);
            assert!(found(text, words).is_empty(), "{text}");
        }
        // An emoji of several characters is one, and so is ß.
        for (text, words) in [
            ("👩\u{200d}💻", "👩"),
            ("❤\u{fe0f}", "❤"),
            ("1\u{fe0f}\u{20e3}", "1"),
            ("👍🏽", "👍"),
            ("🇪🇸", "🇪"),
            ("Fuß", "s"),
        ] {
            assert!(found_with(text, words, true).is_empty(), "{text}");
        }
    }
}
