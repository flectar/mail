//! vCard content lines (RFC 6350 section 3.3): reading them with their
//! parameters decoded per RFC 6868, and writing vCard 4.0 lines.

use std::borrow::Cow;

use crate::carddav::vcard::{decoded_value, escape, render, unfold};

/// One content line. Names are uppercase; the group keeps its case.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Line {
    pub group: Option<String>,
    pub name: String,
    pub params: Vec<Param>,
    /// The value as written, escapes intact, with a vCard 2.1 or 3.0
    /// quoted-printable encoding already decoded.
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Param {
    pub name: String,
    /// The values between unquoted commas, quotes removed and RFC 6868
    /// escapes decoded. A quoted value keeps its commas.
    pub values: Vec<String>,
}

impl Param {
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Self {
            name: name.to_ascii_uppercase(),
            values: vec![value.into()],
        }
    }

    /// The text of a single-valued parameter.
    pub fn text(&self) -> String {
        self.values.join(",")
    }

    /// Every value of a multi-valued parameter such as TYPE, including
    /// those written as one quoted value (`TYPE="voice,home"`).
    pub fn items(&self) -> impl Iterator<Item = &str> {
        self.values
            .iter()
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

impl Line {
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Self {
            group: None,
            name: name.to_ascii_uppercase(),
            params: Vec::new(),
            value: value.into(),
        }
    }

    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params
            .iter()
            .find(|param| param.name.eq_ignore_ascii_case(name))
    }

    pub fn has_param(&self, name: &str) -> bool {
        self.param(name).is_some()
    }

    pub fn with(mut self, name: &str, value: impl Into<String>) -> Self {
        self.params.push(Param::new(name, value));
        self
    }

    /// The value type named by VALUE, lowercase.
    pub fn value_type(&self) -> Option<String> {
        self.param("VALUE")
            .map(|param| param.text().to_ascii_lowercase())
    }
}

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

/// Splits one unfolded content line. Lines without a colon are not
/// content lines and yield `None`.
pub(super) fn parse_line(line: &str) -> Option<Line> {
    let bytes = line.as_bytes();
    let name_end = line.find([';', ':'])?;
    let full_name = line[..name_end].trim();
    if full_name.is_empty() {
        return None;
    }
    let (group, name) = match full_name.rsplit_once('.') {
        Some((group, name)) if !group.is_empty() => (Some(group.to_owned()), name),
        _ => (None, full_name),
    };
    let mut params = Vec::new();
    let mut pos = name_end;
    while bytes.get(pos) == Some(&b';') {
        pos += 1;
        let start = pos;
        while pos < bytes.len() && !matches!(bytes[pos], b'=' | b';' | b':') {
            pos += 1;
        }
        let param_name = line[start..pos].trim().to_ascii_uppercase();
        if bytes.get(pos) != Some(&b'=') {
            // vCard 2.1 and some 3.0 writers name a TYPE value or the
            // quoted-printable encoding alone.
            if param_name == "QUOTED-PRINTABLE" {
                params.push(Param {
                    name: "ENCODING".into(),
                    values: vec![param_name],
                });
            } else if !param_name.is_empty() {
                params.push(Param {
                    name: "TYPE".into(),
                    values: vec![param_name.to_ascii_lowercase()],
                });
            }
            continue;
        }
        pos += 1;
        let mut values = Vec::new();
        loop {
            if bytes.get(pos) == Some(&b'"') {
                let start = pos + 1;
                let end = line[start..].find('"').map(|end| start + end)?;
                values.push(caret_decode(&line[start..end]));
                pos = end + 1;
            } else {
                let start = pos;
                while pos < bytes.len() && !matches!(bytes[pos], b',' | b';' | b':') {
                    pos += 1;
                }
                values.push(caret_decode(&line[start..pos]));
            }
            if bytes.get(pos) == Some(&b',') {
                pos += 1;
            } else {
                break;
            }
        }
        if !param_name.is_empty() {
            params.push(Param {
                name: param_name,
                values,
            });
        }
    }
    if bytes.get(pos) != Some(&b':') {
        return None;
    }
    let head = &line[..pos];
    let raw = &line[pos + 1..];
    let quoted_printable = params.iter().any(|param| {
        param.name == "ENCODING"
            && param
                .values
                .iter()
                .any(|value| value.eq_ignore_ascii_case("QUOTED-PRINTABLE"))
    });
    let value = if quoted_printable {
        decoded_value(head, raw).into_owned()
    } else {
        raw.to_owned()
    };
    // The value is text now: drop the transfer encoding and charset.
    params.retain(|param| {
        param.name != "CHARSET"
            && !(param.name == "ENCODING"
                && param
                    .values
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case("QUOTED-PRINTABLE")))
    });
    Some(Line {
        group,
        name: name.to_ascii_uppercase(),
        params,
        value,
    })
}

/// RFC 6868: `^n` is a newline, `^'` a double quote, `^^` a caret.
fn caret_decode(value: &str) -> String {
    if !value.contains('^') {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '^' {
            match chars.peek() {
                Some('n') => {
                    out.push('\n');
                    chars.next();
                }
                Some('\'') => {
                    out.push('"');
                    chars.next();
                }
                Some('^') => {
                    out.push('^');
                    chars.next();
                }
                _ => out.push('^'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn caret_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '^' => out.push_str("^^"),
            '\n' => out.push_str("^n"),
            '"' => out.push_str("^'"),
            '\r' => {}
            ch if ch.is_control() && ch != '\t' => {}
            ch => out.push(ch),
        }
    }
    out
}

fn param_value(value: &str, always_quote: bool) -> String {
    let encoded = caret_encode(value);
    if always_quote || encoded.contains([',', ';', ':']) {
        format!("\"{encoded}\"")
    } else {
        encoded
    }
}

/// Writes one line: group, name, parameters and the value, which the
/// caller has already escaped for its value type.
pub(super) fn write_line(line: &Line) -> String {
    let mut out = String::new();
    if let Some(group) = &line.group {
        out.push_str(group);
        out.push('.');
    }
    out.push_str(&line.name);
    for param in &line.params {
        out.push(';');
        out.push_str(&param.name);
        out.push('=');
        let always_quote = matches!(param.name.as_str(), "JSPTR" | "JSCOMPS");
        let values: Vec<String> = param
            .values
            .iter()
            .map(|value| param_value(value, always_quote))
            .collect();
        out.push_str(&values.join(","));
    }
    out.push(':');
    out.push_str(&line.value);
    out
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

/// Escapes a TEXT value, or one component value of a structured value.
pub(super) fn text(value: &str) -> String {
    escape(value)
}

/// A structured value: components joined by `;`, the values inside a
/// component joined by `,`.
pub(super) fn structured<S: AsRef<str>>(components: &[Vec<S>]) -> String {
    components
        .iter()
        .map(|values| {
            values
                .iter()
                .map(|value| escape(value.as_ref()))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join(";")
}
