//! The elements of an answer from Exchange Web Services, read into a small
//! tree. Answers are bounded by the request that asked for them, and the
//! nesting by [`MAX_DEPTH`], so the tree is too.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::borrow::Cow;

/// The deepest nesting read before an answer counts as malformed.
pub(super) const MAX_DEPTH: usize = 64;

/// An element, named without its prefix, as servers choose their own.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Element {
    pub(super) name: String,
    attributes: Vec<(String, String)>,
    /// The text directly inside the element, with its references resolved.
    text: String,
    pub(super) children: Vec<Element>,
}

impl Element {
    /// An empty element, for answers that come in another form than XML.
    pub(super) fn named(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            ..Self::default()
        }
    }

    pub(super) fn set_attribute(&mut self, name: &str, value: &str) {
        self.attributes.push((name.to_owned(), value.to_owned()));
    }

    pub(super) fn set_text(&mut self, text: String) {
        self.text = text;
    }

    /// The value of the attribute `name`, without its prefix.
    pub(super) fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The first child named `name`.
    pub(super) fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|child| child.name == name)
    }

    /// The children named `name`.
    pub(super) fn children_named<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |child| child.name == name)
    }

    /// The text of the element, without the space around it.
    pub(super) fn text(&self) -> &str {
        self.text.trim()
    }

    /// The text of the first child named `name`, unless it's empty.
    pub(super) fn text_of(&self, name: &str) -> Option<&str> {
        self.child(name)
            .map(Element::text)
            .filter(|text| !text.is_empty())
    }

    /// The first child named `name` of the first child named `parent`.
    pub(super) fn grandchild(&self, parent: &str, name: &str) -> Option<&Element> {
        self.child(parent)?.child(name)
    }
}

/// The root element of `body`, or `None` when it isn't well-formed XML.
pub(super) fn parse(body: &str) -> Option<Element> {
    let body = without_void_references(body);
    let mut reader = Reader::from_str(&body);
    // The elements being read, outermost first.
    let mut open: Vec<Element> = Vec::new();
    let mut root = None;
    loop {
        match reader.read_event().ok()? {
            Event::Start(start) => {
                if open.len() >= MAX_DEPTH || root.is_some() {
                    return None;
                }
                open.push(element(&start)?);
            }
            Event::Empty(start) => {
                if open.len() >= MAX_DEPTH || root.is_some() {
                    return None;
                }
                let element = element(&start)?;
                match open.last_mut() {
                    Some(parent) => parent.children.push(element),
                    None => root = Some(element),
                }
            }
            Event::Text(content) => {
                if let Some(current) = open.last_mut() {
                    current.text.push_str(&content.xml10_content());
                }
            }
            Event::CData(content) => {
                if let Some(current) = open.last_mut() {
                    current.text.push_str(&content.xml10_content());
                }
            }
            Event::GeneralRef(reference) => {
                let current = open.last_mut()?;
                match reference.resolve_char_ref().ok()? {
                    Some(character) => current.text.push(character),
                    None => current
                        .text
                        .push_str(quick_xml::escape::resolve_predefined_entity(&reference)?),
                }
            }
            Event::End(_) => {
                let element = open.pop()?;
                match open.last_mut() {
                    Some(parent) => parent.children.push(element),
                    None => root = Some(element),
                }
            }
            Event::Eof => break,
            // Declarations, comments and processing instructions.
            _ => {}
        }
    }
    if open.is_empty() { root } else { None }
}

/// `body` without its references to characters there are none of, the null
/// character and halves of surrogate pairs. XML allows no such reference
/// (XML 1.0 section 4.1), but Exchange writes them for what it keeps in
/// names and texts, as the name of a time zone a phone padded with nulls.
fn without_void_references(body: &str) -> Cow<'_, str> {
    let mut parts = body.split("&#");
    let start = parts.next().unwrap_or_default();
    if parts.clone().all(|part| after_void(part).is_none()) {
        return Cow::Borrowed(body);
    }
    let mut kept = String::with_capacity(body.len());
    kept.push_str(start);
    for part in parts {
        match after_void(part) {
            Some(rest) => kept.push_str(rest),
            None => {
                kept.push_str("&#");
                kept.push_str(part);
            }
        }
    }
    Cow::Owned(kept)
}

/// What follows the reference whose `&#` comes right before `text`, when
/// it is to a character there is none of.
fn after_void(text: &str) -> Option<&str> {
    let (number, rest) = text.split_once(';')?;
    let code = match number.strip_prefix('x') {
        Some(hexadecimal) => u32::from_str_radix(hexadecimal, 16),
        None => number.parse(),
    };
    let void = code.is_ok_and(|code| char::from_u32(code).is_none_or(|known| known == '\0'));
    void.then_some(rest)
}

fn element(start: &BytesStart<'_>) -> Option<Element> {
    let name = start.local_name().into_inner().to_owned();
    let mut attributes = Vec::new();
    for attribute in start.attributes() {
        let attribute = attribute.ok()?;
        let key = attribute.key.local_name().into_inner().to_owned();
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .ok()?
            .into_owned();
        attributes.push((key, value));
    }
    Some(Element {
        name,
        attributes,
        text: String::new(),
        children: Vec::new(),
    })
}

/// `text` escaped to stand in XML text or an attribute value.
pub(super) fn escape(text: &str) -> Cow<'_, str> {
    quick_xml::escape::escape(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_elements_attributes_and_text_without_prefixes() {
        let root = parse(concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<s:Body><m:Answer xmlns:m="urn:m" xmlns:t="urn:t">"#,
            r#"<t:ItemId Id="AAMk=" ChangeKey="CQA="/>"#,
            "<t:Subject> Fish &amp; chips &#x2603; <![CDATA[<raw>]]> </t:Subject>",
            "<t:Empty></t:Empty>",
            "</m:Answer></s:Body></s:Envelope>",
        ))
        .unwrap();
        assert_eq!(root.name, "Envelope");
        let answer = root.grandchild("Body", "Answer").unwrap();
        let id = answer.child("ItemId").unwrap();
        assert_eq!(id.attribute("Id"), Some("AAMk="));
        assert_eq!(id.attribute("ChangeKey"), Some("CQA="));
        assert_eq!(
            answer.text_of("Subject"),
            Some("Fish & chips \u{2603} <raw>")
        );
        assert_eq!(answer.text_of("Empty"), None);
        assert_eq!(answer.text_of("Missing"), None);
        assert_eq!(answer.children_named("ItemId").count(), 1);
    }

    #[test]
    fn references_to_no_character_are_left_out() {
        let root = parse(concat!(
            r#"<a Zone="Berlin&#x0;&#0;" Said="&amp;#x0;">"#,
            "<b>One&#xD83D; &#x2603;&#13;two&#x0;</b></a>",
        ))
        .unwrap();
        assert_eq!(root.attribute("Zone"), Some("Berlin"));
        assert_eq!(root.attribute("Said"), Some("&#x0;"));
        assert_eq!(root.text_of("b"), Some("One \u{2603}\rtwo"));
        // Nothing else that isn't XML is let through.
        assert_eq!(parse("<a>&#x;</a>"), None);
        assert_eq!(parse("<a>&#x0</a>"), None);
    }

    #[test]
    fn malformed_or_too_deep_answers_are_none() {
        assert_eq!(parse("<a><b></a>"), None);
        assert_eq!(parse("<a>"), None);
        assert_eq!(parse("<a/><b/>"), None);
        assert_eq!(parse("not xml <"), None);
        let deep = format!(
            "{}{}",
            "<a>".repeat(MAX_DEPTH + 1),
            "</a>".repeat(MAX_DEPTH + 1)
        );
        assert_eq!(parse(&deep), None);
        let deep_enough = format!("{}{}", "<a>".repeat(MAX_DEPTH), "</a>".repeat(MAX_DEPTH));
        assert!(parse(&deep_enough).is_some());
    }

    #[test]
    fn escapes_text_for_requests() {
        assert_eq!(escape(r#"a<b>&"c""#), "a&lt;b&gt;&amp;&quot;c&quot;");
        assert_eq!(escape("AAMkADBh=="), "AAMkADBh==");
    }
}
