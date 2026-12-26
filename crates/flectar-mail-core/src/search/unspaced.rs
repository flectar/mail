//! Text of scripts that put no spaces between words, cut up for the search
//! index.
//!
//! The index finds the start of a word, and its tokenizer (FTS5's unicode61)
//! ends words at spaces and punctuation. In Chinese, Japanese, Thai, Lao,
//! Khmer and Burmese that makes a whole sentence one word, and Korean joins
//! nouns and endings into one. So this text is cut into pieces before it is
//! indexed, and what is searched for the same way: a word is then a phrase of
//! pieces, found wherever it stands.
//!
//! Scripts with thousands of characters are cut into single ones. Those with
//! some dozens are cut into overlapping pairs, and the last character by
//! itself: each character alone would be in nearly every message, and a
//! search would read long lists for each.

use std::borrow::Cow;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};
use unicode_script::{Script, UnicodeScript};

/// Parts the pieces: a space without width, which the tokenizer cuts at. In
/// text that was cut before it changes nothing, so text can be cut again.
const APART: char = '\u{200b}';
/// Characters of the scripts cut into pairs are written this much higher, in
/// a private plane. The tokenizer cuts at the vowels and tones that Thai and
/// others write as marks, and takes private characters for letters.
const PRIVATE: u32 = 0xf0000;
/// Stands where such text is interrupted, so that "会议" isn't found in
/// "年会。议程".
const BREAK: char = '\u{f0000}';

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cut {
    /// Into single characters.
    Singles,
    /// The same, for Korean, which has spaces: a line ends between words.
    Korean,
    /// Into overlapping pairs.
    Pairs,
}

/// How text of `c`'s script is cut, or None when it has spaces between words.
fn cut_of(c: char) -> Option<Cut> {
    match c {
        '\0'..'\u{e00}' => None,
        '\u{4e00}'..='\u{9fff}' | '〆' => Some(Cut::Singles),
        '\u{ac00}'..='\u{d7a3}' => Some(Cut::Korean),
        // Shared by both kinds of kana.
        'ー' | '\u{3099}' | '\u{309a}' => Some(Cut::Pairs),
        _ if !c.is_alphanumeric() && !is_combining_mark(c) => None,
        _ => match c.script() {
            Script::Han => Some(Cut::Singles),
            Script::Hangul => Some(Cut::Korean),
            Script::Bopomofo
            | Script::Hiragana
            | Script::Katakana
            | Script::Thai
            | Script::Lao
            | Script::Khmer
            | Script::Myanmar => Some(Cut::Pairs),
            _ => None,
        },
    }
}

/// Full-width letters and digits, and half-width kana and Hangul.
fn has_other_width(c: char) -> bool {
    matches!(c, '\u{ff00}'..='\u{ffef}')
}

/// Whether the tokenizer has `c` in words, or cuts words at it as at a mark
/// of a script with spaces: not a space or punctuation.
fn in_words(c: char) -> bool {
    c.is_alphanumeric() || is_combining_mark(c) || matches!(c, '\u{f0000}'..='\u{ffffd}')
}

/// Characters without width, which say how a line may break or which form of
/// a character to draw.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{200b}'..='\u{200d}'
            | '\u{2060}'
            | '\u{feff}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{e0100}'..='\u{e01ef}'
    )
}

/// `text` with one way to write what is cut up: letters, digits, kana and
/// Hangul of the usual width, and each run of such text in canonical order
/// and composed (NFC, UAX #15). Kana and Hangul come in parts in the names of
/// files from a Mac, and Burmese is typed with the dot below and the asat in
/// either order. Most text is written that way already, but for its width.
fn composed(text: &str) -> Cow<'_, str> {
    // Half-width kana and Hangul are in parts, as is the vowel am with a ring,
    // and two letters of Lao stand for two each.
    let in_parts = |c| {
        matches!(
            c,
            '\u{ff61}'..='\u{ffdc}' | '\u{e4d}' | '\u{ecd}' | '\u{edc}' | '\u{edd}'
        )
    };
    let in_order = !text.contains(in_parts) && is_nfc_quick(text.chars()) == IsNormalized::Yes;
    if in_order && !text.contains(has_other_width) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let mut add = |c: char| {
        if !in_order && cut_of(c).is_some() {
            run.push(c);
        } else {
            end_run(&mut run, &mut out);
            out.push(c);
        }
    };
    for c in text.chars() {
        match c {
            // Their usual forms stand alone, behind a space.
            '\u{ff9e}' => add('\u{3099}'),
            '\u{ff9f}' => add('\u{309a}'),
            // Lao ho no and ho mo, which are also typed as two letters.
            '\u{edc}' | '\u{edd}' => c.nfkc().for_each(&mut add),
            _ if has_other_width(c) => c.nfkc().for_each(&mut add),
            _ => add(c),
        }
    }
    end_run(&mut run, &mut out);
    Cow::Owned(out)
}

/// Moves `run` to the end of `out`, composed.
fn end_run(run: &mut String, out: &mut String) {
    run.nfc().for_each(|c| push_vowel(out, c));
    run.clear();
}

/// Adds `c` to `out`, and writes the Thai and Lao vowel am as one character
/// where it comes as its two parts, a ring above and the vowel aa. NFC leaves
/// them, as their equivalence is one of compatibility. A tone mark stands
/// before am and after the ring (Unicode, 16.1 and 16.2). One typed before
/// the ring is accepted too.
fn push_vowel(out: &mut String, c: char) {
    let (ring, am) = match c {
        '\u{e32}' => ('\u{e4d}', '\u{e33}'),
        '\u{eb2}' => ('\u{ecd}', '\u{eb3}'),
        _ => return out.push(c),
    };
    let mut before = out.chars().rev();
    let tone = match before.next() {
        Some(last) if last == ring => None,
        Some(tone @ ('\u{e48}'..='\u{e4b}' | '\u{ec8}'..='\u{ecb}'))
            if before.next() == Some(ring) =>
        {
            out.pop();
            Some(tone)
        }
        _ => return out.push(c),
    };
    out.pop();
    out.extend(tone);
    out.push(am);
}

/// What came between two characters of such text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Between {
    Nothing,
    Spaces,
    /// The end of a line, which plain-text mail has inside words.
    LineEnd,
    Other,
}

/// How cut-up text ends, for one to be searched for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// With other text.
    Other,
    /// With a whole piece.
    Piece,
    /// With a character that is the first of a pair in longer text.
    HalfPair,
}

struct Pieces {
    out: String,
    /// The first of a pair whose second may follow, and whether it was the
    /// second of another.
    open: Option<(char, bool)>,
}

impl Pieces {
    fn push_private(&mut self, c: char) {
        let private = u16::try_from(c)
            .ok()
            .and_then(|c| char::from_u32(PRIVATE + u32::from(c)));
        self.out.push(private.unwrap_or(c));
    }

    /// Writes the last character of a run of pairs by itself.
    fn end_pairs(&mut self) {
        if let Some((c, _)) = self.open.take() {
            self.push_private(c);
            self.out.push(APART);
        }
    }
}

/// `text` cut up, and how it ends; None when it has nothing to cut up. In
/// text to be searched for, the last character of a pair isn't written by
/// itself: it can be anywhere there.
fn cut_up(text: &str, searched_for: bool) -> Option<(String, End)> {
    if !text
        .chars()
        .any(|c| has_other_width(c) || cut_of(c).is_some())
    {
        return None;
    }
    let text = composed(text);
    let mut pieces = Pieces {
        out: String::with_capacity(text.len() * 2),
        open: None,
    };
    let mut last: Option<Cut> = None;
    let mut between = Between::Nothing;
    for c in text.chars() {
        let Some(cut) = cut_of(c) else {
            if last.is_some() {
                if is_invisible(c) {
                    continue;
                }
                between = match (c, between) {
                    _ if in_words(c) => {
                        pieces.end_pairs();
                        last = None;
                        Between::Nothing
                    }
                    ('\r', _) => between,
                    ('\n', Between::Nothing | Between::Spaces) => Between::LineEnd,
                    (' ' | '\t', Between::Nothing | Between::Spaces) => Between::Spaces,
                    _ => Between::Other,
                };
            }
            pieces.out.push(c);
            continue;
        };
        match last {
            None => {
                if pieces.out.chars().next_back().is_some_and(in_words) {
                    pieces.out.push(APART);
                }
            }
            Some(last) => {
                let joined = match between {
                    Between::Nothing => true,
                    Between::LineEnd => last != Cut::Korean && cut != Cut::Korean,
                    Between::Spaces | Between::Other => false,
                };
                if !joined {
                    pieces.end_pairs();
                    pieces.out.extend([BREAK, APART]);
                }
            }
        }
        if cut == Cut::Pairs {
            let first = pieces.open.replace((c, false));
            if let Some((first, _)) = first {
                pieces.push_private(first);
                pieces.push_private(c);
                pieces.out.push(APART);
                pieces.open = Some((c, true));
            }
        } else {
            pieces.end_pairs();
            pieces.out.extend([c, APART]);
        }
        last = Some(cut);
        between = Between::Nothing;
    }
    let end = match (last, pieces.open) {
        (None, _) => End::Other,
        (Some(_), Some((_, false))) => End::HalfPair,
        (Some(_), _) => End::Piece,
    };
    if searched_for && matches!(pieces.open, Some((_, true))) {
        pieces.open = None;
    }
    pieces.end_pairs();
    Some((pieces.out, end))
}

/// `text` as the search index takes it. Text of other scripts stays as it is.
pub(crate) fn indexed(text: &str) -> Cow<'_, str> {
    cut_up(text, false).map_or(Cow::Borrowed(text), |(text, _)| Cow::Owned(text))
}

/// The FTS5 expression for `words`, which have no quote in them: the words in
/// this order, with `starts` the last one only started.
pub(super) fn matching(words: &str, starts: bool) -> String {
    let star = |starts: bool| if starts { "*" } else { "" };
    let as_written = format!("\"{words}\"{}", star(starts));
    let Some((pieces, end)) = cut_up(words, true) else {
        return as_written;
    };
    // A full-width quote is a plain one now, which would end the string. The
    // index is cut there too.
    let pieces = pieces.replace('"', " ");
    let starts = match end {
        End::Other => starts,
        End::Piece => false,
        End::HalfPair => true,
    };
    // Mail and files kept before text was cut up are indexed again in the
    // background, and found as they were until then. The words as written
    // stay in the query afterwards: they find nothing the pieces don't, for
    // one look into the index, and the query needn't know how far that is.
    format!("(\"{pieces}\"{} OR {as_written})", star(starts))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pieces of `text`, with the private characters as they were, `|`
    /// between pieces and `/` for a break.
    fn pieces(text: &str) -> String {
        indexed(text)
            .trim_end_matches(APART)
            .chars()
            .map(|c| match c {
                APART => '|',
                BREAK => '/',
                '\u{f0001}'..='\u{ffffd}' => char::from_u32(u32::from(c) - PRIVATE).unwrap(),
                c => c,
            })
            .collect()
    }

    #[test]
    fn text_with_spaces_between_words_stays_as_it_is() {
        for text in [
            "",
            "Quarterly report, l'offre & 12:30",
            "Grüße aus Köln",
            "Bé Dọn Dẹp cafe\u{301}",
            "مرحبا بالعالم",
            "हिन्दी में",
            "Привет — “quoted”。",
        ] {
            assert!(matches!(indexed(text), Cow::Borrowed(same) if same == text));
        }
    }

    #[test]
    fn large_scripts_are_cut_into_characters_and_small_ones_into_pairs() {
        assert_eq!(pieces("十二月会议"), "十|二|月|会|议");
        assert_eq!(pieces("주간회의"), "주|간|회|의");
        assert_eq!(pieces("データ"), "デー|ータ|タ");
        assert_eq!(
            pieces("ที่นี่"),
            "ท\u{e35}|\u{e35}\u{e48}|\u{e48}น|น\u{e35}|\u{e35}\u{e48}|\u{e48}"
        );
        assert_eq!(pieces("会議の資料"), "会|議|の|資|料");
        assert_eq!(pieces("2026年会议abc"), "2026|年|会|议|abc");
        assert_eq!(pieces("𠮷野"), "𠮷|野");
    }

    #[test]
    fn punctuation_and_spaces_interrupt_and_a_line_end_does_not() {
        assert_eq!(pieces("年会。议程"), "年|会|。/|议|程");
        assert_eq!(pieces("회의 자료"), "회|의| /|자|료");
        assert_eq!(pieces("かな、かな"), "かな|、な|/|かな|な");
        for wrapped in ["会\n议", "会\r\n议", "会 \r\n议"] {
            assert!(!pieces(wrapped).contains('/'), "{wrapped:?}");
        }
        assert_eq!(pieces("か\nな"), "\nかな|な");
        // An empty line, an indented one, and the end of a Korean one.
        for apart in ["会\n\n议", "会\r\n\r\n议", "会\n  议", "회\n의", "会\n의"] {
            assert!(pieces(apart).contains('/'), "{apart:?}");
        }
        // Spaces without width are for line breaks, as Khmer has them.
        assert_eq!(pieces("កខ\u{200b}គ"), pieces("កខគ"));
        assert_eq!(pieces("葛\u{e0100}城"), "葛|城");
    }

    #[test]
    fn each_character_is_written_one_way() {
        assert_eq!(pieces("ﾃﾞｰﾀ"), pieces("データ"));
        assert_eq!(pieces("か\u{3099}き\u{3099}"), pieces("がぎ"));
        assert_eq!(pieces("\u{1112}\u{116c}\u{110b}\u{1174}"), pieces("회의"));
        assert_eq!(indexed("ＡＢＣ１２"), "ABC12");
        assert_eq!(pieces("\u{f9b4}"), pieces("領"));
        // Burmese, with the dot below and the asat in either order.
        assert_eq!(
            pieces("ခ\u{103d}င\u{103a}\u{1037}"),
            pieces("ခ\u{103d}င\u{1037}\u{103a}")
        );
        // Thai and Lao, with a tone and a lower vowel in either order.
        assert_eq!(pieces("ผ\u{e49}\u{e39}"), pieces("ผ\u{e39}\u{e49}"));
        assert_eq!(pieces("ຜ\u{ec9}\u{eb9}"), pieces("ຜ\u{eb9}\u{ec9}"));
        // The vowel am in parts, and with a tone.
        for (parts, whole) in [
            ("ท\u{e4d}\u{e32}", "ท\u{e33}"),
            ("น\u{e4d}\u{e49}\u{e32}", "น\u{e49}\u{e33}"),
            ("น\u{e49}\u{e4d}\u{e32}", "น\u{e49}\u{e33}"),
            ("ກ\u{ecd}\u{eb2}", "ກ\u{eb3}"),
            ("ນ\u{ecd}\u{ec9}\u{eb2}", "ນ\u{ec9}\u{eb3}"),
            ("ນ\u{ec9}\u{ecd}\u{eb2}", "ນ\u{ec9}\u{eb3}"),
        ] {
            assert_eq!(pieces(parts), pieces(whole), "{parts}");
        }
        assert_eq!(pieces("น\u{e49}\u{e33}"), "น\u{e49}|\u{e49}\u{e33}|\u{e33}");
        // Lao ho no and ho mo as two letters.
        assert_eq!(pieces("\u{edc}ັງ"), pieces("\u{eab}\u{e99}ັງ"));
        assert_eq!(pieces("\u{edd}າ"), pieces("\u{eab}\u{ea1}າ"));
        // The ring and the vowel by themselves stay.
        assert_eq!(
            pieces("ก\u{e4d}ข\u{e32}"),
            "ก\u{e4d}|\u{e4d}ข|ข\u{e32}|\u{e32}"
        );
        // What isn't cut up stays as it is beside it.
        assert_eq!(pieces("cafe\u{301}会"), "cafe\u{301}|会");
    }

    #[test]
    fn a_wide_quote_does_not_end_the_words() {
        assert_eq!(matching("a＂b", true), "(\"a b\"* OR \"a＂b\"*)");
        assert_eq!(matching("会＂议", true).matches('"').count(), 4);
    }

    #[test]
    fn text_cut_up_before_stays_as_it_is() {
        for text in [
            "十二月会议，安排",
            "会\n議の資料、データ。abc入力 ﾃﾞｰﾀ",
            "회의 자료를 abc",
            "การประชุมที่สำนักงาน 2026 ครั้ง",
            "か、abcか。\r\n\r\nか",
            "น\u{e4d}\u{e49}\u{e32} ခ\u{103d}င\u{103a}\u{1037}",
            "会\u{200b}议\u{200b}abc\u{200b}",
        ] {
            let once = indexed(text).into_owned();
            assert_eq!(indexed(&once), once, "{text}");
        }
    }
}
