//! Names and addresses the way a screen shows them, where one can be written
//! from right to left and what is around it from left to right. Keep these
//! out of fields to edit, searches, copied text, links to open and mail.

use crate::link_safety::names_a_person;
use crate::mime::{is_bidi_control, subject_itself, without_bidi_controls};
use std::borrow::Cow;
use unicode_bidi::{BidiClass, Direction, bidi_class, get_base_direction};

// Unicode's marks around a part that keeps its own direction
// (https://www.unicode.org/reports/tr9/#Explicit_Directional_Isolates).
const LEFT_TO_RIGHT_ISOLATE: char = '\u{2066}';
const FIRST_STRONG_ISOLATE: char = '\u{2068}';
const POP_ISOLATE: char = '\u{2069}';
/// Count as letters, which nobody sees.
const LEFT_TO_RIGHT_MARK: char = '\u{200E}';
const RIGHT_TO_LEFT_MARK: char = '\u{200F}';

/// What mail programs in Arabic and Hebrew write in front of a subject when
/// someone answers or forwards it
/// (https://en.wikipedia.org/wiki/List_of_email_subject_abbreviations).
/// `mime::base_subject`, which forms conversations, doesn't know them.
const ANSWER_WORDS: [&str; 6] = ["رد", "إعادة توجيه", "השב", "תשובה", "הועבר", "העברה"];

fn breaks_line(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

fn goes_right_to_left(c: char) -> bool {
    matches!(bidi_class(c), BidiClass::R | BidiClass::AL | BidiClass::AN)
}

/// A name, or other text on one line, without what could turn the text
/// after it around. Joiners stay, as Persian needs them.
pub fn label(text: &str) -> Cow<'_, str> {
    let text = without_bidi_controls(text);
    if text.contains(breaks_line) {
        text.replace(breaks_line, " ").into()
    } else {
        text
    }
}

/// Whether a subject with a reply prefix or a tag in front of it reads from
/// right to left. A text goes the way of its first letter, and that is the
/// "R" of "Re:" when someone answers an Arabic message, so only what comes
/// after them counts. None for any other text.
pub fn subject_right_to_left(text: &str) -> Option<bool> {
    // Latin letters alone all go one way.
    if text.is_ascii() {
        return None;
    }
    let mut subject = subject_itself(text);
    while let Some(rest) = ANSWER_WORDS
        .iter()
        .find_map(|word| subject.strip_prefix(word)?.trim_start().strip_prefix(':'))
    {
        subject = subject_itself(rest);
    }
    if subject.len() == text.len() {
        return None;
    }
    match get_base_direction(subject) {
        Direction::Rtl => Some(true),
        Direction::Ltr => Some(false),
        Direction::Mixed => None,
    }
}

/// A subject for a notification. The system takes a text's direction from its
/// first letter, so a mark comes before a prefix that goes the other way.
pub fn subject(text: &str) -> Cow<'_, str> {
    let text = label(text);
    let mark = match (subject_right_to_left(&text), get_base_direction(&*text)) {
        (Some(true), Direction::Ltr) => RIGHT_TO_LEFT_MARK,
        (Some(false), Direction::Rtl) => LEFT_TO_RIGHT_MARK,
        _ => return text,
    };
    format!("{mark}{text}").into()
}

/// A web address, a host or an email address. Its parts stay in order, even
/// two next to each other that are both written from right to left (UAX #9,
/// HL4). A control in it shows as its code, so that two addresses never look
/// the same.
pub fn address(text: &str) -> Cow<'_, str> {
    let unsafe_char = |c| is_bidi_control(c) || breaks_line(c);
    if text.is_ascii() && !text.contains(breaks_line) {
        return text.into();
    }
    let text = if text.contains(unsafe_char) {
        let mut escaped = String::with_capacity(text.len());
        for c in text.chars() {
            if unsafe_char(c) {
                let mut bytes = [0; 4];
                escaped.extend(percent_encoding::percent_encode(
                    c.encode_utf8(&mut bytes).as_bytes(),
                    percent_encoding::NON_ALPHANUMERIC,
                ));
            } else {
                escaped.push(c);
            }
        }
        Cow::Owned(escaped)
    } else {
        Cow::Borrowed(text)
    };
    if !text.contains(goes_right_to_left) {
        return text;
    }
    let mut shown = String::with_capacity(text.len());
    shown.push(LEFT_TO_RIGHT_ISOLATE);
    let delimiter = |c: char| ".@:/?#[]!$&'()*+,;=".contains(c);
    for part in text.split_inclusive(delimiter) {
        let literal = part.trim_end_matches(delimiter);
        if literal.contains(goes_right_to_left) {
            shown.push(LEFT_TO_RIGHT_ISOLATE);
            shown.push_str(literal);
            shown.push(POP_ISOLATE);
            shown.push_str(&part[literal.len()..]);
        } else {
            shown.push_str(part);
        }
    }
    shown.push(POP_ISOLATE);
    shown.into()
}

/// What a message calls someone, which is a name or an address.
pub fn person(text: &str) -> Cow<'_, str> {
    if names_a_person(text) {
        label(text)
    } else {
        address(text)
    }
}

/// Several people in a row, each apart from the next, so that a comma in a
/// name isn't taken for one between two. None when all are written from left
/// to right, which needs nothing.
pub fn people<'a>(people: impl Iterator<Item = &'a str> + Clone) -> Option<String> {
    let turns = |c| goes_right_to_left(c) || is_bidi_control(c);
    if !people.clone().any(|text| text.contains(turns)) {
        return None;
    }
    let apart = people.map(|text| {
        let text = person(text);
        if text.starts_with(LEFT_TO_RIGHT_ISOLATE) {
            text.into_owned()
        } else {
            format!("{FIRST_STRONG_ISOLATE}{text}{POP_ISOLATE}")
        }
    });
    Some(apart.collect::<Vec<_>>().join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_bidi::{BidiInfo, Level};

    /// The letters from left to right as a screen shows them.
    fn shown(text: &str, level: Level) -> String {
        let info = BidiInfo::new(text, Some(level));
        assert_eq!(info.paragraphs.len(), 1);
        let paragraph = &info.paragraphs[0];
        without_bidi_controls(&info.reorder_line(paragraph, paragraph.range.clone())).into_owned()
    }

    #[test]
    fn a_label_holds_nothing_that_acts_on_the_text_after_it() {
        assert_eq!(
            label("ליאור\u{2069}\r\n\u{202e}(Ada)\u{2029}42"),
            "ליאור  (Ada) 42"
        );
        assert_eq!(label("می\u{200c}نا"), "می\u{200c}نا");
    }

    #[test]
    fn a_subject_reads_the_way_of_its_own_words() {
        for (text, right_to_left) in [
            ("Re: דוח Q3 (סופי)", Some(true)),
            ("[team] Fwd: RE:  דוח", Some(true)),
            ("[Fwd: דוח]", Some(true)),
            ("[team] דוח", Some(true)),
            ("回复：דוח", Some(true)),
            ("Re: Q3 דוח", Some(false)),
            ("[עבודה] Re: Plans (2)", Some(false)),
            ("رد: Plans (2)", Some(false)),
            ("Re: إعادة توجيه : Plans (2)", Some(false)),
            ("השב: Re: דוח (2)", Some(true)),
            ("ردود: Plans", None),
            ("Re: 2026 – 2027", None),
            ("Re: \u{2068}דוח\u{2069}", None),
            ("דוח Q3", None),
            ("Q3 דוח", None),
            ("Notes: דוח", None),
            ("Re: Plans", None),
            ("", None),
        ] {
            assert_eq!(subject_right_to_left(text), right_to_left, "{text}");
        }
        assert_eq!(subject("Re: דוח\u{202e} Q3"), "\u{200f}Re: דוח Q3");
        assert_eq!(subject("رد: Plans (2)"), "\u{200e}رد: Plans (2)");
        for unchanged in ["דוח Q3", " דוח", "השב: דוח", "Re: Q3 דוח", "Re: Plans", ""]
        {
            assert_eq!(subject(unchanged), unchanged);
        }
    }

    #[test]
    fn the_parts_of_an_address_stay_in_order_in_both_directions() {
        for (raw, expected) in [
            ("ada@אב.גד.example", "ada@בא.דג.example"),
            ("אב@גד.הו", "בא@דג.וה"),
            (
                "https://אב.גד/הו/זח?ט=י&n=42",
                "https://בא.דג/וה/חז?ט=י&n=42",
            ),
        ] {
            let address = address(raw);
            assert_eq!(without_bidi_controls(&address), raw);
            for base in [Level::ltr(), Level::rtl()] {
                assert_eq!(shown(&address, base), expected);
            }
        }
        assert_eq!(
            address("mailto:a\u{202e}@example.com"),
            "mailto:a%E2%80%AE@example.com"
        );
        assert_eq!(
            address("https://bücher.de/a?b=1"),
            "https://bücher.de/a?b=1"
        );
    }

    #[test]
    fn people_in_a_row_stay_in_order() {
        assert_eq!(people(["Ada", "José"].into_iter()), None);
        let row = people(["דנה, Ada", "Bo", "אב@גד.הו"].into_iter()).unwrap();
        assert_eq!(without_bidi_controls(&row), "דנה, Ada, Bo, אב@גד.הו");
        assert_eq!(shown(&row, Level::ltr()), "Ada ,הנד, Bo, בא@דג.וה");
        assert_eq!(shown(&row, Level::rtl()), "בא@דג.וה ,Bo ,Ada ,הנד");
        // A name can't turn the next one around.
        let row = people(["Ada\u{202e}", "Bo"].into_iter()).unwrap();
        assert_eq!(shown(&row, Level::ltr()), "Ada, Bo");
    }
}
