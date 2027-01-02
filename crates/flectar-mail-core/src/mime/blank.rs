//! HTML that shows nothing beside the words sent with it as plain text
//! (#2153). A sender lists the forms of one message by how faithful they are,
//! and the reader takes the last one that it can show (RFC 2046, 5.1.4). An
//! HTML part without any content isn't one, so the plain text is taken.
//!
//! What counts is what the reader would draw. Where that takes more than a
//! look at the elements to tell, the HTML counts as showing something and is
//! shown as it is.

use crate::translate::document::{Element, Node, parse};

/// Most HTML shows something early on, so its beginning is looked at first.
const BEGINNING: usize = 8 * 1024;

/// The smallest side of a picture anyone looks at, as in the reader. Smaller
/// ones are trackers and spacers.
const SMALLEST_IMAGE: f32 = 4.0;

/// The HTML of a body, unless it shows nothing while `text` says something.
pub(crate) fn without_blank_html(html: Option<String>, text: Option<&str>) -> Option<String> {
    html.filter(|html| {
        !(text.is_some_and(|text| !is_blank_text(text))
            && is_blank(html)
            // The text of a message with HTML alone is read from the HTML,
            // also what the sender hides in it.
            && text != Some(super::html_to_text(html).as_str()))
    })
}

/// Whether the reader would draw nothing of `html`: no words, no picture
/// larger than a tracker, loaded or not, and no box with a color or a border.
fn is_blank(html: &str) -> bool {
    let shows =
        |html: &str| parse(html).is_none_or(|document| Page::of(&document).shows(&document));
    if html.len() > BEGINNING {
        // Up to its last tag, as half of a `&nbsp;` would count as words.
        let beginning = &html[..html.floor_char_boundary(BEGINNING)];
        if shows(&beginning[..beginning.rfind('<').unwrap_or(0)]) {
            return false;
        }
    }
    !shows(html)
}

fn is_blank_text(text: &str) -> bool {
    text.chars().all(|c| {
        c.is_whitespace()
            || c.is_control()
            // Characters without a shape, which fill the space after a
            // preview line.
            || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
                | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}')
    })
}

/// What a page's style sheets can do.
#[derive(Default)]
struct Page {
    /// Draw something, such as a background.
    draws: bool,
    /// Show what an element's own style hides.
    reveals: bool,
}

impl Page {
    fn of(document: &Element) -> Self {
        let mut page = Self::default();
        page.read(document);
        page
    }

    fn read(&mut self, element: &Element) {
        for child in &element.children {
            match child {
                Node::Text(sheet) if element.name == "style" => {
                    let sheet = sheet.to_ascii_lowercase();
                    let has = |words: &[&str]| words.iter().any(|word| sheet.contains(word));
                    let sides = ["border-collapse", "border-spacing"];
                    let borders = sheet.matches("border").count();
                    let layout: usize = sides.iter().map(|side| sheet.matches(side).count()).sum();
                    self.draws |= borders > layout
                        || has(&[
                            "background",
                            "outline",
                            "shadow",
                            "content",
                            "url(",
                            "image",
                        ]);
                    self.reveals |= has(&["display", "visibility", "opacity"]);
                }
                Node::Element(inner) => self.read(inner),
                Node::Text(_) => {}
            }
        }
    }

    fn shows(&self, document: &Element) -> bool {
        self.draws || self.draws_in(document, true)
    }

    /// Whether `element` or something in it is drawn. Its text shows only
    /// where the element around it is `visible`.
    fn draws_in(&self, element: &Element, visible: bool) -> bool {
        let name = element.name.as_str();
        if matches!(
            name,
            "head" | "title" | "style" | "script" | "template" | "meta" | "link" | "base"
        ) {
            return false;
        }
        let style = declarations(element);
        let value = |property: &str| {
            let mut found = style.iter().rev().filter(|(name, _)| name == property);
            found.next().map(|(_, value)| value.as_str())
        };
        let hidden = value("display") == Some("none")
            || value("opacity").is_some_and(|value| value.parse() == Ok(0.0));
        if hidden && !self.reveals {
            return false;
        }
        let visible = match value("visibility") {
            Some("hidden" | "collapse") => self.reveals,
            Some(_) => true,
            None => visible,
        };
        let plain = is_plain(name) || name == "img" && is_tiny(element, value);
        if visible && (!plain || paints(element, &style)) {
            return true;
        }
        element.children.iter().any(|child| match child {
            Node::Text(text) => visible && !is_blank_text(text),
            Node::Element(inner) => self.draws_in(inner, visible),
        })
    }
}

/// Whether an image asks for fewer than [`SMALLEST_IMAGE`] pixels on a side, by
/// its own style or else its attribute. One without a size isn't tiny.
fn is_tiny<'a>(image: &'a Element, style: impl Fn(&str) -> Option<&'a str>) -> bool {
    ["width", "height"].iter().any(|&side| {
        let attribute = || {
            let found = image.attrs.iter().find(|(name, _)| name == side);
            found.map(|(_, value)| value.as_str())
        };
        let length = style(side)
            .filter(|value| *value != "auto")
            .or_else(attribute);
        length
            .and_then(|length| length.trim().trim_end_matches("px").parse::<f32>().ok())
            .is_some_and(|length| (0.0..SMALLEST_IMAGE).contains(&length))
    })
}

/// Elements that show only what is in them. A picture, a line across the page
/// or the dot of a list entry shows by itself.
fn is_plain(name: &str) -> bool {
    matches!(
        name,
        "" | "html"
            | "body"
            | "div"
            | "span"
            | "p"
            | "br"
            | "wbr"
            | "font"
            | "center"
            | "a"
            | "b"
            | "strong"
            | "i"
            | "em"
            | "u"
            | "s"
            | "strike"
            | "del"
            | "ins"
            | "small"
            | "big"
            | "sub"
            | "sup"
            | "code"
            | "tt"
            | "pre"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "main"
            | "table"
            | "caption"
            | "colgroup"
            | "col"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
    )
}

/// An element's own style, each property with its value, in small letters.
fn declarations(element: &Element) -> Vec<(String, String)> {
    let style = element.attrs.iter().find(|(name, _)| name == "style");
    style
        .iter()
        .flat_map(|(_, style)| style.split(';'))
        .filter_map(|declaration| declaration.split_once(':'))
        .map(|(property, value)| {
            let value = value.to_ascii_lowercase();
            let value = value.trim().trim_end_matches("!important").trim_end();
            (property.trim().to_ascii_lowercase(), value.to_owned())
        })
        .collect()
}

/// Whether an element's own box is drawn. The color of the whole page alone
/// says nothing.
fn paints(element: &Element, style: &[(String, String)]) -> bool {
    let page = matches!(element.name.as_str(), "html" | "body");
    let by_attribute = element
        .attrs
        .iter()
        .any(|(name, value)| match name.as_str() {
            "background" => !value.trim().is_empty(),
            "bgcolor" => !page,
            "border" => value.trim() != "0",
            "frame" | "rules" => true,
            _ => false,
        });
    by_attribute
        || style.iter().any(|(property, value)| {
            let property = property.as_str();
            let line = property.starts_with("border") || property.starts_with("outline");
            let none = matches!(
                value.as_str(),
                "" | "none" | "transparent" | "initial" | "unset" | "0" | "0 0"
            ) || line && has_no_width(value);
            let draws = match property {
                "border-collapse" | "border-spacing" => false,
                _ if property.starts_with("background") => !page,
                _ => {
                    ["border", "outline", "content"]
                        .iter()
                        .any(|name| property.starts_with(name))
                        || property.ends_with("shadow")
                }
            };
            draws && !none || value.contains("url(") || value.contains("gradient(")
        })
}

/// Whether the numbers in a border's or an outline's value are all 0, as in
/// `0 solid #ccc`, and there is one.
fn has_no_width(value: &str) -> bool {
    let mut numbers = value
        .split_whitespace()
        .filter(|word| word.starts_with(|c: char| c.is_ascii_digit() || c == '.'))
        .map(|word| word.trim_end_matches(|c: char| c.is_ascii_alphabetic()));
    let zero = |number: &str| number.parse() == Ok(0.0);
    numbers.next().is_some_and(zero) && numbers.all(zero)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_left_out(html: &str) -> bool {
        let html = super::super::sanitize_html(html);
        without_blank_html(Some(html), Some("The words")).is_none()
    }

    #[test]
    fn html_without_any_content_gives_way_to_the_text() {
        let filler = "<p style='margin:0'>&nbsp;</p>".repeat(1000);
        for html in [
            "",
            "<html><body></body></html>",
            "<html><head><title>News</title><meta charset=utf-8></head><body bgcolor='#eeeeee'>\
             <!-- words --></body></html>",
            "<div dir=ltr><br></div>",
            "<p>&nbsp;</p><p>\u{200b}&zwnj;&#847;</p>",
            "<style>p{margin:0} table{border-collapse:collapse}</style>\
             <body style='background-color:white'><p><span><o:p></o:p></span></p></body>",
            "<table border=0 cellpadding=0 style='border:0'><tr><td></td></tr></table>",
            "<div style='display:none;max-height:0'>Words for the preview</div>",
            "<div style='visibility:hidden'>Hidden <img src='https://example.com/a.png'></div>",
            "<div style='opacity:0'>Hidden</div>",
            filler.as_str(),
            // Pictures that count who opened the message.
            "<body><img src='https://example.com/o.gif' width=1 height=1></body>",
            "<img src='https://example.com/o.gif' width='1px' border=0>",
            "<img src='https://example.com/o.gif' style='width:1px;height:1px;border:0'>",
            "<img src='https://example.com/o.gif' width=600 style='height:0'>",
            "<table style='border:0px solid #ccc;background:0 0;box-shadow:0 0'>\
             <tr><td></td></tr></table>",
        ] {
            assert!(is_left_out(html), "{html:.200}");
        }
    }

    /// The first look at a long page ends between two tags, wherever its limit
    /// falls.
    #[test]
    fn a_long_blank_page_is_cut_between_tags() {
        let line = "<p>&nbsp;</p>";
        for start in 0..line.len() {
            let html = format!("{}{}", " ".repeat(start), line.repeat(1000));
            assert!(is_blank(&html), "{start}");
        }
    }

    #[test]
    fn html_that_shows_something_stays() {
        let late = format!(
            "{}<b>End</b>",
            "<p style='margin:0'>&nbsp;</p>".repeat(1000)
        );
        for html in [
            "<p>.</p>",
            // The reader doesn't know the attribute.
            "<div hidden>Words</div>",
            // A picture, also one that waits for the reader's leave, one that
            // came with the message and one that can't be found.
            "<img src='https://example.com/a.png'>",
            "<div><img src='cid:logo'></div>",
            "<img alt='Offer'>",
            "<img src='https://example.com/a.png' width=600 height=40>",
            "<img src='https://example.com/a.png' width='100%'>",
            "<img src='https://example.com/a.png' style='width:2%;height:auto'>",
            "<img src='https://example.com/a.png' width=1 height=1 style='width:90px;height:90px'>",
            "<table bgcolor='#336699'><tr><td height=40></td></tr></table>",
            "<table><tr><td background='https://example.com/a.png'></td></tr></table>",
            "<div style='background:#369;height:40px'></div>",
            "<div style='background-image:url(https://example.com/a.png)'></div>",
            "<body style='background-image:url(https://example.com/a.png)'></body>",
            "<table border=1><tr><td></td></tr></table>",
            "<div style='border-top:1px solid red'></div>",
            "<div style='border:0.5px solid red'></div>",
            "<div style='border-style:solid;border-width:0 0 1px'></div>",
            "<div style='box-shadow:0 2px 8px #ccc;height:40px'></div>",
            "<div style='background:0 0 #369;height:40px'></div>",
            "<hr>",
            "<ul><li></li></ul>",
            "<style>.top{background:red;height:9px}</style><div class=top></div>",
            // The style sheet shows it again.
            "<style>.wide{display:block!important}</style><p class=wide style='display:none'>Hi</p>",
            "<div style='visibility:hidden'>No <b style='visibility:visible'>Yes</b></div>",
            // Cut off after its first words.
            "<html><body><table><tr><td>Dear Ana, <a href='https://exam",
            late.as_str(),
        ] {
            assert!(!is_left_out(html), "{html:.200}");
        }
    }

    #[test]
    fn html_stays_without_other_words_to_show() {
        let kept = |html: &str, text: Option<&str>| {
            without_blank_html(Some(html.to_owned()), text).is_some()
        };
        assert!(kept("<p></p>", None));
        assert!(kept("<p></p>", Some("")));
        assert!(kept("<p></p>", Some(" \r\n\u{200b}")));
        // The text read from the HTML itself, with what the sender hides.
        let hidden = "<div style='display:none'>Only for the preview</div><p></p>";
        let text = super::super::html_to_text(hidden);
        assert!(!text.is_empty());
        assert!(kept(hidden, Some(&text)));
        assert!(!kept(hidden, Some("Other words")));
        assert_eq!(without_blank_html(None, Some("Words")), None);
    }
}
