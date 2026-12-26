//! What an email template made from a message starts with (#1668): its subject
//! and what its sender wrote, without the messages it quotes and the
//! signature. The user reads it in an editor before anything is saved, so
//! where nothing says for sure that a part is quoted, it stays: too much is
//! deleted there, and what is missing nobody sees.

use crate::Core;
use crate::agents::is_end_to_end_encrypted;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::mime::{html_description, html_to_text, is_forward_subject, subject_without_markers};
use crate::models::{MessageDetail, Signature, TemplateFromMessage};
use crate::translate::document::{Element, Node, parse, write};
use crate::translate::{is_quote, is_reply_header, starts_quote};

/// How many lines a signature can have whose separator lost its space, as
/// two hyphens can also part the text.
const SIGNATURE_LINES: usize = 10;

impl Core {
    /// None for an end-to-end encrypted message, as templates are stored
    /// unencrypted.
    pub async fn template_from_message(
        &self,
        message_id: i64,
    ) -> Result<Option<TemplateFromMessage>> {
        let (message, signatures) = self
            .db
            .read(move |conn| {
                let message = repo::messages::detail(conn, message_id)?;
                let mut signatures = Vec::new();
                if message.is_outgoing {
                    signatures = repo::settings::get(conn)?.signature_list;
                    signatures.retain(|signature| signature.account_id == message.account_id);
                }
                Ok((message, signatures))
            })
            .await?;
        if is_end_to_end_encrypted(&message) {
            return Ok(None);
        }
        // A long message takes a while to read, and the database has one reader.
        tokio::task::spawn_blocking(move || Some(made_from(&message, &signatures)))
            .await
            .map_err(|error| CoreError::Other(error.to_string()))
    }
}

fn made_from(message: &MessageDetail, signatures: &[Signature]) -> TemplateFromMessage {
    let subject = subject_without_markers(&message.subject);
    let text = message.text_body.as_deref();
    let html = message.html_body.as_deref();
    let document = html.and_then(parse);
    // What a message was forwarded for is the message in it.
    let own = (!is_forward_subject(&message.subject)).then(|| {
        let (source, part) = source(text, html, document.as_ref(), true);
        let body = own_lines(&source, &subject);
        (without_signature(body, signatures).join("\n"), part)
    });
    let (body, part) = own.filter(|(body, _)| !body.is_empty()).unwrap_or_else(|| {
        let (source, part) = source(text, html, document.as_ref(), false);
        (tidy(source.lines()).join("\n"), part)
    });
    TemplateFromMessage {
        subject,
        body,
        leaves_out: part.as_ref().is_some_and(has_more_than_text)
            || message.attachments.iter().any(|file| !file.in_body),
    }
}

// ---- The HTML -------------------------------------------------------------

/// The text a template is made of, and the HTML it stands for. The text part
/// has the lines as the sender's app wrote them, but in some mail it only says
/// to open the message elsewhere.
fn source(
    text: Option<&str>,
    html: Option<&str>,
    document: Option<&Element>,
    own: bool,
) -> (String, Option<Element>) {
    let part = document.map(|document| shown(document, own, &mut false));
    let letters = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).count();
    let text = text.filter(|text| !text.trim().is_empty());
    // Whether the text part says what the HTML does, or only a part of it.
    let is_whole = |text: &str| {
        document.is_none_or(|document| {
            let whole = html_to_text(&write(&shown(document, false, &mut false)));
            letters(text) >= letters(&whole).div_ceil(2)
        })
    };
    let source = match (text, &part, html) {
        (Some(text), _, _) if is_whole(text) => text.to_owned(),
        (_, Some(part), _) => html_description(&write(part)),
        (_, None, Some(html)) => html_description(html),
        (_, None, None) => String::new(),
    };
    (source, part)
}

/// A copy of what an element shows. With `own`, a quote is only a line that
/// begins with ">" there, as in plain text, and `ended` tells that nothing
/// after it is the sender's own.
fn shown(element: &Element, own: bool, ended: &mut bool) -> Element {
    let mut children = Vec::with_capacity(element.children.len());
    for child in &element.children {
        let inner = match child {
            Node::Text(_) => {
                children.push(child.clone());
                continue;
            }
            Node::Element(inner) => inner,
        };
        if is_hidden(inner) {
            continue;
        }
        if own && starts_quote(inner) {
            *ended = true;
        } else if own && is_quote(inner) && !only_indents(inner) {
            children.push(Node::Element(Element {
                name: "div".into(),
                attrs: Vec::new(),
                children: vec![Node::Text(">".into())],
            }));
        } else {
            children.push(Node::Element(shown(inner, own, ended)));
            let apart = !matches!(element.name.as_str(), "li" | "td" | "th");
            if inner.name == "p" && apart && !is_without_space(inner) {
                children.push(Node::Element(Element {
                    name: "br".into(),
                    attrs: Vec::new(),
                    children: Vec::new(),
                }));
            }
        }
        if *ended {
            break;
        }
    }
    Element {
        name: element.name.clone(),
        attrs: element.attrs.clone(),
        children,
    }
}

fn attribute<'a>(element: &'a Element, name: &str) -> Option<&'a str> {
    let mut attributes = element.attrs.iter();
    attributes
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.trim())
}

/// The values an element's own style gives the property.
fn style<'a>(element: &'a Element, property: &'a str) -> impl Iterator<Item = &'a str> {
    attribute(element, "style")
        .unwrap_or_default()
        .split(';')
        .filter_map(|declaration| declaration.split_once(':'))
        .filter(move |(name, _)| name.trim().eq_ignore_ascii_case(property))
        .map(|(_, value)| value.trim())
}

fn is_hidden(element: &Element) -> bool {
    attribute(element, "hidden").is_some()
        || style(element, "display").any(|value| value.to_ascii_lowercase().starts_with("none"))
}

/// A quote element without a line beside it is how web mail indents text.
fn only_indents(element: &Element) -> bool {
    element.name == "blockquote"
        && attribute(element, "type").is_none()
        && attribute(element, "cite").is_none()
        && attribute(element, "class").is_none()
        && style(element, "border").any(|value| value.eq_ignore_ascii_case("none"))
        && style(element, "border-left").next().is_none()
}

/// A paragraph that stands right above the next, as word processors write a
/// line.
fn is_without_space(element: &Element) -> bool {
    let below = style(element, "margin")
        .filter_map(|sides| {
            let sides: Vec<&str> = sides.split_whitespace().collect();
            sides.get(2).or(sides.first()).copied()
        })
        .chain(style(element, "margin-bottom"))
        .last();
    match below {
        Some(below) => below.starts_with('0') && !below.starts_with("0."),
        None => attribute(element, "class").is_some_and(|class| class.starts_with("Mso")),
    }
}

/// Whether plain text can't keep all that the element shows: a picture, or
/// formatting.
fn has_more_than_text(element: &Element) -> bool {
    let has = match element.name.as_str() {
        "img" => is_seen(element),
        "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "del" | "h1" | "h2" | "h3" | "h4"
        | "h5" | "h6" | "ul" | "ol" | "table" => true,
        "a" => is_named_link(element),
        _ => {
            style(element, "font-weight").any(|value| {
                value.starts_with("bold") || value.parse::<u32>().is_ok_and(|weight| weight >= 600)
            }) || style(element, "font-style").any(|value| value.starts_with("italic"))
                || style(element, "text-decoration")
                    .any(|value| value.contains("underline") || value.contains("line-through"))
        }
    };
    has || element.children.iter().any(|child| match child {
        Node::Element(inner) => has_more_than_text(inner),
        Node::Text(_) => false,
    })
}

/// A picture somebody can see. One a pixel wide or high only tells the sender
/// that the message was opened, or keeps a space.
fn is_seen(picture: &Element) -> bool {
    let tiny = |size: &str| {
        let size = size.trim_end_matches("!important").trim_end();
        let size = size.strip_suffix("px").unwrap_or(size).trim_end();
        size.parse::<f32>().is_ok_and(|size| size <= 1.0)
    };
    !["width", "height"]
        .into_iter()
        .any(|side| attribute(picture, side).is_some_and(tiny) || style(picture, side).any(tiny))
}

/// A link that shows other words than its address.
fn is_named_link(link: &Element) -> bool {
    let Some(address) = attribute(link, "href") else {
        return false;
    };
    let words = html_to_text(&write(link));
    let words = words.trim();
    let bare = |address: &str| {
        let address = address.strip_prefix("mailto:").unwrap_or(address);
        let address = address.split_once("://").map_or(address, |(_, rest)| rest);
        address.trim_end_matches('/').to_owned()
    };
    !words.is_empty() && bare(words) != bare(address)
}

// ---- The text -------------------------------------------------------------

/// The lines the sender wrote: without the quoted ones and the line that
/// introduces them, a quoted message's header and all after it, and the
/// signature.
fn own_lines<'a>(text: &'a str, subject: &str) -> Vec<&'a str> {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut in_signature = false;
    let mut in_header = false;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('>') {
            // An answer can follow the quote, below the signature too.
            in_signature = false;
            continue;
        }
        if in_signature || is_signature_separator(&lines, index) {
            in_signature = true;
            continue;
        }
        let begins_header = !in_header && header_value(trimmed).is_some();
        in_header = header_value(trimmed).is_some();
        if begins_header && quotes_message(&lines[index..], subject) {
            // The rule above the header goes with it.
            while kept.last().is_some_and(|last| is_blank_or_rule(last)) {
                kept.pop();
            }
            break;
        }
        if is_reply_header(trimmed) {
            let above = kept.last().copied().unwrap_or_default();
            let names_message = |line: &str| line.contains('@') || has_time(line);
            let wrapped = trimmed.starts_with(|c: char| c == '<' || c.is_lowercase())
                && !has_time(trimmed)
                && names_message(above);
            let marked = lines[index + 1..]
                .iter()
                .map(|line| line.trim())
                .find(|line| !line.is_empty())
                .is_some_and(|line| line.starts_with('>'));
            // Without quote marks below it, it says when or by whom, as "As my
            // father always wrote:" doesn't.
            if marked || wrapped || names_message(trimmed) {
                if wrapped {
                    kept.pop();
                }
                if marked {
                    continue;
                }
                break;
            }
        }
        // The line phones put below what is written on them.
        if trimmed.starts_with("Sent from my ") && trimmed.chars().count() <= 60 {
            continue;
        }
        kept.push(line);
    }
    tidy(kept.into_iter())
}

/// Lines without space at their ends, and one empty line at most between two.
fn tidy<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut kept: Vec<&str> = Vec::new();
    for line in lines.map(str::trim_end) {
        if !line.is_empty() || kept.last().is_some_and(|last| !last.is_empty()) {
            kept.push(line);
        }
    }
    while kept.last().is_some_and(|last| last.is_empty()) {
        kept.pop();
    }
    kept
}

/// A time of day, such as 10:00.
fn has_time(line: &str) -> bool {
    line.as_bytes().windows(4).any(|part| {
        part[0].is_ascii_digit()
            && part[1] == b':'
            && part[2].is_ascii_digit()
            && part[3].is_ascii_digit()
    })
}

/// The separator line above a signature, "-- ". Without its space it counts
/// only where a few lines are left below it.
fn is_signature_separator(lines: &[&str], index: usize) -> bool {
    let line = lines[index].trim_end_matches('\r');
    line == "-- "
        || (line == "--"
            && lines[index + 1..]
                .iter()
                .map(|line| line.trim())
                .take_while(|line| !line.starts_with('>'))
                .filter(|line| !line.is_empty())
                .take(SIGNATURE_LINES + 1)
                .count()
                <= SIGNATURE_LINES)
}

/// What a header line such as "Subject: Prices" says, in any language: a
/// short name, a colon and the value.
fn header_value(line: &str) -> Option<&str> {
    let line = line.trim_start_matches('*').trim_start();
    let colon = line.find([':', '：'])?;
    let name = line[..colon].trim_end_matches('*').trim();
    let short = name.chars().count() <= 20 && name.split_whitespace().count() <= 2;
    let value = line[colon..].trim_start_matches([':', '：']);
    (!name.is_empty() && short).then(|| value.trim_matches(|c: char| c == '*' || c.is_whitespace()))
}

/// Whether these lines begin with the header of the message this one answers:
/// three or more header lines, one of which has the subject. An address, a
/// price list or times written the same way are the sender's own.
fn quotes_message(lines: &[&str], subject: &str) -> bool {
    let header = lines
        .iter()
        .map(|line| line.trim())
        // A long list of recipients goes on in the next line.
        .take_while(|line| header_value(line).is_some() || line.contains('@'))
        .take(20);
    let (mut count, mut same) = (0, false);
    for value in header.filter_map(header_value) {
        count += 1;
        same |= !subject.is_empty() && subject_without_markers(value) == subject;
    }
    count >= 3 && same
}

/// An empty line, or one such as "-----Original Message-----" or underscores.
fn is_blank_or_rule(line: &str) -> bool {
    let line = line.trim();
    line.is_empty() || line.starts_with("-----") || line.starts_with("_____")
}

/// The lines without the account's own signature at their end, which can stand
/// there without a separator.
fn without_signature<'a>(mut lines: Vec<&'a str>, signatures: &[Signature]) -> Vec<&'a str> {
    let ends_at = signatures
        .iter()
        .flat_map(|signature| {
            [
                html_to_text(&signature.html),
                html_description(&signature.html),
            ]
        })
        .filter_map(|text| {
            let signature = tidy(text.trim().lines());
            let start = lines.len().checked_sub(signature.len())?;
            let same = |(line, own): (&&str, &&str)| line.trim() == own.trim();
            let ends = !signature.is_empty() && lines[start..].iter().zip(&signature).all(same);
            // Anything above it makes it more than a message of these words.
            (ends && start > 0 && lines[start - 1].is_empty()).then_some(start)
        })
        .min();
    if let Some(start) = ends_at {
        lines.truncate(start);
    }
    while lines.last().is_some_and(|last| last.is_empty()) {
        lines.pop();
    }
    lines
}

#[cfg(test)]
#[path = "template_from_message_tests.rs"]
mod tests;
