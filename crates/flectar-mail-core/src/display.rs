//! Plain-text labels for mail. Keep these out of editable fields, search
//! keys, the clipboard, links to open and addresses to send to.

use crate::mime::{is_bidi_control, without_bidi_controls};
use std::borrow::Cow;
use unicode_bidi::{BidiClass, bidi_class};

const FSI: char = '\u{2068}';
const LRI: char = '\u{2066}';
const PDI: char = '\u{2069}';

fn breaks_line(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// A single label. A supplied PDI could end our isolate early, as could
/// a paragraph break. Keep joiners, combining marks and the original script.
pub fn label(text: &str) -> Cow<'_, str> {
    let text = without_bidi_controls(text);
    if text.contains(breaks_line) {
        text.replace(breaks_line, " ").into()
    } else {
        text
    }
}

/// One name or other free-text value inside a sentence or list. The first
/// strong letter in the value determines its direction independently.
pub fn inline(text: &str) -> String {
    let text = label(text);
    if text.is_empty() {
        return String::new();
    }
    format!("{FSI}{text}{PDI}")
}

fn needs_isolation(c: char) -> bool {
    matches!(bidi_class(c), BidiClass::R | BidiClass::AL | BidiClass::AN)
}

/// A standalone URL, host or email address. Keep its parts in LTR order
/// and let each part shape independently (UAX #9, HL4 example 3). Even
/// two adjacent RTL domain labels can otherwise swap sides of a dot.
/// Escape controls visibly so two different destinations stay distinct.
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
    if !text.contains(needs_isolation) {
        return text;
    }
    let mut shown = String::with_capacity(text.len());
    shown.push(LRI);
    let delimiter = |c: char| ".@:/?#[]!$&'()*+,;=".contains(c);
    for part in text.split_inclusive(delimiter) {
        let literal = part.trim_end_matches(delimiter);
        if literal.contains(needs_isolation) {
            shown.push(LRI);
            shown.push_str(literal);
            shown.push(PDI);
            shown.push_str(&part[literal.len()..]);
        } else {
            shown.push_str(part);
        }
    }
    shown.push(PDI);
    shown.into()
}

/// A sender picker or recipient menu entry. The angle brackets belong to
/// the address, even when the name starts or ends with RTL letters.
pub fn mailbox(name: &str, email: &str) -> String {
    let name = label(name);
    let name = name.trim();
    let email = email.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(email) {
        return address(email).into_owned();
    }
    let email = address(email);
    if name.contains(needs_isolation) || email.starts_with(LRI) {
        format!("{LRI}{FSI}{name}{PDI} <{email}>{PDI}")
    } else {
        format!("{name} <{email}>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_bidi::{BidiInfo, Level};

    fn visual(text: &str, level: Level) -> String {
        let info = BidiInfo::new(text, Some(level));
        assert_eq!(info.paragraphs.len(), 1);
        let paragraph = &info.paragraphs[0];
        without_bidi_controls(&info.reorder_line(paragraph, paragraph.range.clone())).into_owned()
    }

    #[test]
    fn an_untrusted_value_cannot_close_a_label_or_override_its_neighbours() {
        let name = "ليلى\u{2069}\r\n\u{202e}(Ada)\u{2029}42";
        assert_eq!(inline(name), "\u{2068}ليلى  (Ada) 42\u{2069}");
        assert_eq!(label("می\u{200c}نا"), "می\u{200c}نا");
        assert_eq!(inline(""), "");
        assert_eq!(mailbox(" \u{202e}", "ada@team.example"), "ada@team.example");
        let shown = mailbox(name, "ada@team.example");
        for base in [Level::ltr(), Level::rtl()] {
            assert!(visual(&shown, base).ends_with(" <ada@team.example>"));
        }
    }

    #[test]
    fn address_parts_keep_their_order_in_either_paragraph_direction() {
        for (raw, expected) in [
            ("ada@אב.גד.example", "ada@בא.דג.example"),
            ("אב@גד.הו", "בא@דג.וה"),
            (
                "https://אב.גד/הו/זח?ט=י&n=42",
                "https://בא.דג/וה/חז?ט=י&n=42",
            ),
        ] {
            let shown = address(raw);
            assert_eq!(without_bidi_controls(&shown), raw);
            for base in [Level::ltr(), Level::rtl()] {
                assert_eq!(visual(&shown, base), expected);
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
}
