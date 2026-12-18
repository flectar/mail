//! vCard documents (RFC 6350 section 3.1) as content lines.

use std::borrow::Cow;

use crate::carddav::vcard::{render, unfold};
use crate::jsconvert::line::{Line, parse_line, write_line};

/// The properties of the one vCard in `input`, without BEGIN and END.
/// Fails unless the input holds exactly one card.
pub(super) fn parse_card(input: &str) -> Result<Vec<Line>, super::Error> {
    let mut lines = Vec::new();
    let mut depth = 0usize;
    let mut cards = 0usize;
    for raw in unfold(input) {
        if raw.trim().is_empty() {
            continue;
        }
        let Some(line) = parse_line(&raw) else {
            continue;
        };
        if line.name == "BEGIN" && line.value.trim().eq_ignore_ascii_case("VCARD") {
            depth += 1;
            cards += 1;
            if depth > 1 {
                return Err(super::Error::new("nested vCard"));
            }
            continue;
        }
        if line.name == "END" && line.value.trim().eq_ignore_ascii_case("VCARD") {
            if depth == 0 {
                return Err(super::Error::new("END:VCARD without BEGIN"));
            }
            depth -= 1;
            continue;
        }
        if depth == 1 {
            lines.push(line);
        }
    }
    if cards != 1 || depth != 0 {
        return Err(super::Error::new("input is not exactly one vCard"));
    }
    Ok(lines)
}

/// A complete vCard 4.0 document with CRLF line ends, folded at 75
/// octets.
pub(super) fn write_card(lines: &[Line]) -> String {
    let mut out: Vec<Cow<'_, str>> = Vec::with_capacity(lines.len() + 3);
    out.push("BEGIN:VCARD".into());
    out.push("VERSION:4.0".into());
    out.extend(lines.iter().map(|line| Cow::Owned(write_line(line))));
    out.push("END:VCARD".into());
    render(out)
}
