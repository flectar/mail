//! What an email template made from a message starts with (#1668): its subject
//! and what its sender wrote, without the messages it quotes and the
//! signature. The user reads it in an editor before anything is saved, so
//! where nothing says for sure that a part is quoted, it stays: too much is
//! deleted there, and what is missing nobody sees.

use crate::Core;
use crate::agents::is_end_to_end_encrypted;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::mime::{
    has_reply_prefix, html_description, html_to_text, is_forward_subject, subject_without_markers,
};
use crate::models::{MessageDetail, Signature, TemplateFromMessage};
use crate::translate::document::{Element, Node, parse, write};
use crate::translate::{WROTE, starts_quote};

/// How many lines a signature can have whose separator lost its space, as
/// two hyphens can also part the text.
const SIGNATURE_LINES: usize = 10;

/// What the first line of a quoted message's header is called, in the
/// languages mail apps write it in.
const FROM: &[&str] = &[
    "from",
    "von",
    "de",
    "da",
    "van",
    "från",
    "fra",
    "od",
    "lähettäjä",
    "saatja",
    "feladó",
    "kimden",
    "gönderen",
    "expéditeur",
    "mittente",
    "remitente",
    "от",
    "от кого",
    "від",
    "από",
    "差出人",
    "送信者",
    "发件人",
    "寄件者",
    "보낸 사람",
    "보낸사람",
    "מאת",
    "من",
];

/// Which parts of a message a template is made of.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Parts {
    /// All of them.
    All,
    /// All but the signature: a message that answers none quotes none, and
    /// what looks like a quote in it is there on purpose.
    Unsigned,
    /// What the sender wrote to answer a message.
    Answer,
}

impl Core {
    /// None for an end-to-end encrypted message, as templates are stored
    /// unencrypted.
    pub async fn template_from_message(
        &self,
        message_id: i64,
    ) -> Result<Option<TemplateFromMessage>> {
        let (message, references, signatures) = self
            .db
            .read(move |conn| {
                let message = repo::messages::detail(conn, message_id)?;
                let mut signatures = Vec::new();
                if message.is_outgoing {
                    signatures = repo::settings::get(conn)?.signature_list;
                    signatures.retain(|signature| signature.account_id == message.account_id);
                }
                let references = repo::messages::has_references(conn, message_id)?;
                Ok((message, references, signatures))
            })
            .await?;
        if is_end_to_end_encrypted(&message) {
            return Ok(None);
        }
        // A long message takes a while to read, and the database has one reader.
        crate::tasks::spawn_blocking(move || Some(made_from(&message, references, &signatures)))
            .await
            .map_err(|error| CoreError::Other(error.to_string()))
    }
}

/// `references` tells whether the message names others, as answers do. Not all
/// apps write that, and some do in a forward, whose subject tells.
fn made_from(
    message: &MessageDetail,
    references: bool,
    signatures: &[Signature],
) -> TemplateFromMessage {
    let subject = subject_without_markers(&message.subject);
    let text = message.text_body.as_deref();
    let html = message.html_body.as_deref();
    let document = html.and_then(parse);
    let parts = if references || has_reply_prefix(&message.subject) {
        Parts::Answer
    } else {
        Parts::Unsigned
    };
    // What a message was forwarded for is the message in it.
    let own = (!is_forward_subject(&message.subject)).then(|| {
        let (source, part) = source(text, html, document.as_ref(), parts);
        let body = own_lines(&source, &subject, parts);
        (without_signature(body, signatures).join("\n"), part)
    });
    let (body, part) = own.filter(|(body, _)| !body.is_empty()).unwrap_or_else(|| {
        let (source, part) = source(text, html, document.as_ref(), Parts::All);
        (tidy(source.lines()).join("\n"), part)
    });
    TemplateFromMessage {
        subject,
        body,
        // HTML too large to be read here is no plain text either.
        leaves_out: part.as_ref().map_or(html.is_some(), has_more_than_text)
            || message.attachments.iter().any(|file| !file.in_body),
    }
}

// ---- The HTML -------------------------------------------------------------

/// The text a template is made of, and the HTML it stands for. The text part
/// has the lines as the sender's app wrote them, but in some mail it only says
/// to open the message elsewhere, and a message without one is stored with a
/// text made of its HTML, which leaves out more than a template needs to.
fn source(
    text: Option<&str>,
    html: Option<&str>,
    document: Option<&Element>,
    parts: Parts,
) -> (String, Option<Element>) {
    let part = document.map(|document| shown(document, parts, &mut false));
    let letters =
        |text: &str| -> Vec<char> { text.chars().filter(|c| c.is_alphanumeric()).collect() };
    let text = text.filter(|text| !text.trim().is_empty());
    // Whether the text part says what the HTML does, or only a part of it.
    let is_whole = |text: &str| {
        document.is_none_or(|document| {
            let whole = html_to_text(&write(&shown(document, Parts::All, &mut false)));
            letters(text).len() >= letters(&whole).len().div_ceil(2)
        })
    };
    // A text part keeps the CR of its line breaks, which no conversion writes.
    let is_made_of_html = |text: &str| {
        !text.contains('\r')
            && html.is_some_and(|html| letters(text) == letters(&html_to_text(html)))
    };
    let source = match (text, &part, html) {
        (Some(text), _, _) if !is_made_of_html(text) && is_whole(text) => text.to_owned(),
        (_, Some(part), _) => html_description(&write(part)),
        (_, None, Some(html)) => html_description(html),
        (_, None, None) => String::new(),
    };
    (source, part)
}

/// A copy of what an element shows. In an answer, a quote is only a line that
/// begins with ">" there, as in plain text, and `ended` tells that nothing
/// after it is the sender's own.
fn shown(element: &Element, parts: Parts, ended: &mut bool) -> Element {
    let is_element = |node: &Node| matches!(node, Node::Element(_));
    let last = element.children.iter().rposition(is_element);
    let has_quote = element
        .children
        .iter()
        .any(|child| matches!(child, Node::Element(inner) if inner.name == "blockquote"));
    let mut children = Vec::with_capacity(element.children.len());
    for (index, child) in element.children.iter().enumerate() {
        let inner = match child {
            Node::Text(_) => {
                children.push(child.clone());
                continue;
            }
            Node::Element(inner) => inner,
        };
        if is_hidden(inner) || (parts != Parts::All && is_signature(inner)) {
            continue;
        }
        let answers = parts == Parts::Answer;
        if answers && starts_quote(inner) {
            *ended = true;
        } else if answers && (is_quote(inner) || (has_quote && has_class(inner, "gmail_attr"))) {
            children.push(Node::Element(Element {
                name: "div".into(),
                attrs: Vec::new(),
                children: vec![Node::Text(">".into())],
            }));
        } else {
            children.push(Node::Element(shown(inner, parts, ended)));
            // Browsers leave space below these, but not at a cell's end.
            let apart = match element.name.as_str() {
                "li" | "ul" | "ol" => false,
                "td" | "th" => last != Some(index),
                _ => true,
            };
            if matches!(inner.name.as_str(), "p" | "ul" | "ol") && apart && !is_without_space(inner)
            {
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

fn has_class(element: &Element, class: &str) -> bool {
    attribute(element, "class")
        .is_some_and(|classes| classes.split_ascii_whitespace().any(|name| name == class))
}

fn is_signature(element: &Element) -> bool {
    has_class(element, "gmail_signature") || has_class(element, "moz-signature")
}

/// A quoted message, or the line some apps mark above one. The box that web
/// mail puts around both isn't one: people write inside it, below the quote
/// or between its parts.
fn is_quote(element: &Element) -> bool {
    (element.name == "blockquote" && !only_indents(element))
        || has_class(element, "yahoo_quoted")
        || has_class(element, "moz-cite-prefix")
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
    attribute(element, "type").is_none()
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
    has_marks(element) || has_color_or_sizes(element, false, "", &mut None)
}

/// Whether some of the text has a color, or not all of it the same size. Many
/// apps write the size and the black of every message.
fn has_color_or_sizes<'a>(
    element: &'a Element,
    colored: bool,
    size: &'a str,
    seen: &mut Option<&'a str>,
) -> bool {
    // A link has a color of its own.
    if element.name == "a" {
        return false;
    }
    let is_font = element.name == "font";
    let own = |name| attribute(element, name).filter(|_| is_font);
    let colored = style(element, "color")
        .last()
        .or(own("color"))
        .map_or(colored, is_color);
    let size = style(element, "font-size")
        .last()
        .or(own("size"))
        .unwrap_or(size);
    element.children.iter().any(|child| match child {
        Node::Element(inner) => has_color_or_sizes(inner, colored, size, seen),
        Node::Text(text) => {
            text.contains(char::is_alphanumeric) && (colored || *seen.get_or_insert(size) != size)
        }
    })
}

/// Whether a CSS color looks other than the black or dark gray of text.
fn is_color(value: &str) -> bool {
    let value = value.trim_end_matches("!important").trim();
    let value = value.to_ascii_lowercase();
    let channels: Vec<u32> = if let Some(hex) = value.strip_prefix('#') {
        let wide = if hex.len() < 6 { 1 } else { 2 };
        hex.as_bytes()
            .chunks(wide)
            .take(3)
            .filter_map(|channel| std::str::from_utf8(channel).ok())
            .filter_map(|channel| u32::from_str_radix(channel, 16).ok())
            .map(|channel| if wide == 1 { channel * 17 } else { channel })
            .collect()
    } else if let Some(channels) = value.strip_prefix("rgb") {
        channels
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|channel| channel.parse().ok())
            .take(3)
            .collect()
    } else {
        return !matches!(
            &*value,
            "" | "black" | "windowtext" | "canvastext" | "currentcolor" | "inherit" | "initial"
        );
    };
    channels.iter().any(|&channel| channel > 64)
}

fn has_marks(element: &Element) -> bool {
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
        Node::Element(inner) => has_marks(inner),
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

/// The lines the sender wrote, without the signature. In an answer the quoted
/// ones go too, with the line that introduces them, and a quoted message's
/// header and all after it.
fn own_lines<'a>(text: &'a str, subject: &str, parts: Parts) -> Vec<&'a str> {
    let answers = parts == Parts::Answer;
    let lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut in_signature = false;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if answers && trimmed.starts_with('>') {
            // An answer can follow the quote, below the signature too.
            in_signature = false;
            continue;
        }
        if in_signature || is_signature_separator(&lines, index) {
            in_signature = true;
            continue;
        }
        if answers && quotes_message(&lines, index, subject) {
            // The rule above the header goes with it.
            while kept.last().is_some_and(|last| is_blank_or_rule(last)) {
                kept.pop();
            }
            break;
        }
        if answers && trimmed.ends_with([':', '：']) {
            let marked = lines[index + 1..]
                .iter()
                .map(|line| line.trim())
                .find(|line| !line.is_empty())
                .is_some_and(|line| line.starts_with('>'));
            // Long ones go over two lines.
            let above = index.checked_sub(1).map(|above| lines[above]);
            let above = above.filter(|above| {
                kept.last() == Some(above) && has_date(above) && !ends_sentence(above)
            });
            let goes_on = trimmed.starts_with(|c: char| c == '<' || c.is_lowercase());
            // One that broke within a name begins with a capital letter.
            let names = marked && trimmed.contains('@');
            let wrapped = above
                .filter(|above| goes_on || (names && has_time(above)))
                .map(|above| format!("{} {trimmed}", above.trim()))
                .filter(|header| introduces_quote(header, marked));
            if wrapped.is_some() || introduces_quote(trimmed, marked) {
                if wrapped.is_some() {
                    kept.pop();
                }
                if marked {
                    continue;
                }
                break;
            }
        }
        kept.push(line);
    }
    let mut kept = tidy(kept.into_iter());
    // The line phones put below what is written on them.
    if kept.last().is_some_and(|last| {
        last.trim_start().starts_with("Sent from my ")
            && last.chars().count() <= 60
            && !ends_sentence(last)
    }) {
        kept.pop();
    }
    tidy(kept.into_iter())
}

/// Whether a line says who wrote what follows, as in "On 3 Nov 2026 at 10:00,
/// Ana wrote:". Without quote marks below it, only a date and a time before
/// that word tell it from a sentence.
fn introduces_quote(line: &str, marked: bool) -> bool {
    let line = line.to_lowercase();
    let line = line.as_str();
    let mut writers = WROTE.iter().flat_map(|word| {
        line.match_indices(word)
            .map(move |(at, word)| (&line[..at], word, &line[at + word.len()..]))
    });
    writers.any(|(before, word, after)| {
        // The word stands alone, but for the ending of a verb, as in "napisala"
        // or "написала". Chinese, Japanese and Korean don't part it from others,
        // and end the line with it.
        let is_spaced = word.starts_with(|c: char| c < '\u{700}');
        let stands_apart = if is_spaced {
            let ending = after.split(|c: char| !c.is_alphabetic()).next();
            !before.ends_with(char::is_alphanumeric)
                && matches!(ending, Some("" | "a" | "а" | "л" | "ла"))
        } else {
            let after = after.trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '：'));
            after.is_empty()
        };
        // "Par écrit" is no verb.
        let is_verb = word != "écrit" || before.trim_end().ends_with(" a");
        let dated = has_date(before) && has_time(before) && !has_date(after);
        stands_apart && is_verb && (marked || dated)
    })
}

fn ends_sentence(line: &str) -> bool {
    line.trim_end()
        .ends_with(['.', '!', '?', ':', ';', '…', '。', '！', '？', '：'])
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

/// A date with its year, or in digits, such as 3/11.
fn has_date(line: &str) -> bool {
    let year =
        |digits: &str| digits.len() == 4 && (digits.starts_with("19") || digits.starts_with("20"));
    line.split(|c: char| !c.is_ascii_digit()).any(year)
        || line.as_bytes().windows(3).any(|part| {
            part[0].is_ascii_digit()
                && matches!(part[1], b'.' | b'/' | b'-')
                && part[2].is_ascii_digit()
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

/// The name and the value of a header line such as "Subject: Prices", in any
/// language: a short name, a colon and the value.
fn header(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start_matches('*').trim_start();
    let colon = line.find([':', '：'])?;
    let name = line[..colon].trim_end_matches('*').trim();
    let short = name.chars().count() <= 20 && name.split_whitespace().count() <= 2;
    let value = line[colon..].trim_start_matches([':', '：']);
    let value = value.trim_matches(|c: char| c == '*' || c.is_whitespace());
    (!name.is_empty() && short).then_some((name, value))
}

/// Whether the header of the message this one answers begins at `index`:
/// three or more header lines, one of which has the subject. They stand apart
/// from the text above, and the first says who it is from, or the line above
/// that a message follows. An address, a price list or the details of an
/// event written the same way are the sender's own.
fn quotes_message(lines: &[&str], index: usize, subject: &str) -> bool {
    let above = index.checked_sub(1).map(|above| lines[above].trim());
    let apart = above.is_none_or(|above| is_blank_or_rule(above) || above.starts_with('>'));
    let announced = above
        .is_some_and(|above| above.starts_with("-----") && above.contains(char::is_alphabetic));
    let names_sender = || {
        header(lines[index].trim()).is_some_and(|(name, value)| {
            // "From" is a word for a time or a trip too.
            let is_when = !value.contains('@') && (has_time(value) || has_date(value));
            FROM.contains(&&*name.to_lowercase()) && !is_when
        })
    };
    if subject.is_empty() || !apart || !(announced || names_sender()) {
        return false;
    }
    let values = lines[index..]
        .iter()
        .map(|line| line.trim())
        // A long list of recipients goes on in the next line.
        .take_while(|line| header(line).is_some() || line.contains('@'))
        .take(20)
        .filter_map(header)
        .map(|(_, value)| value);
    let (mut count, mut same) = (0, false);
    for value in values {
        count += 1;
        same |= subject_without_markers(value) == subject;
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
