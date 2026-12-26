//! How deeply HTML nests as the HTML parser builds it. The parser looks
//! through the elements open around most tags it meets, so its work grows
//! with the square of the nesting, and a few megabytes of nested tags kept
//! the sanitizer busy for minutes. This runs the same parser over the markup
//! without building a tree, and stops as soon as it holds more elements open
//! than any message needs.

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, Tracer, TreeSink};
use html5ever::{Attribute, LocalName, ParseOpts, QualName, local_name, ns};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How much markup the parser reads between two checks. A tag takes at least
/// three bytes, so markup that nests and closes again between two checks
/// stays under about 85 levels, too few to cost anything.
const CHUNK_BYTES: usize = 256;

/// Whether the parser holds more than `limit` elements open at some point
/// while it reads `html` the way the sanitizer does: as the content of a
/// `<div>`. Elements a misnested tag closed, which the parser may open again,
/// count as open.
pub(super) fn deeper_than(html: &str, limit: usize) -> bool {
    let mut parser = html5ever::parse_fragment(
        Names::default(),
        ParseOpts::default(),
        QualName::new(None, ns!(html), local_name!("div")),
        Vec::new(),
        false,
    );
    let mut rest = html;
    while !rest.is_empty() {
        let mut end = rest.len().min(CHUNK_BYTES);
        while !rest.is_char_boundary(end) {
            end += 1;
        }
        parser.process(StrTendril::from_slice(&rest[..end]));
        rest = &rest[end..];
        let open = Count::default();
        parser.tokenizer.sink.trace_handles(&open);
        if open.0.get() > limit {
            return true;
        }
    }
    false
}

/// Counts the elements the parser holds.
#[derive(Default)]
struct Count(Cell<usize>);

impl Tracer for Count {
    type Handle = Rc<QualName>;

    fn trace_handle(&self, _: &Rc<QualName>) {
        self.0.set(self.0.get() + 1);
    }
}

/// A sink that keeps no tree, only each element's name, which the parser
/// asks for as it goes. Tests also have it list the elements it creates.
struct Names {
    document: Rc<QualName>,
    created: Option<RefCell<Vec<String>>>,
}

impl Default for Names {
    fn default() -> Self {
        Self {
            document: Rc::new(unnamed()),
            created: None,
        }
    }
}

/// The name of a node that isn't an element.
fn unnamed() -> QualName {
    QualName::new(None, ns!(), LocalName::from(""))
}

impl TreeSink for Names {
    type Handle = Rc<QualName>;
    type Output = Vec<String>;
    type ElemName<'a> = &'a QualName;

    fn finish(self) -> Vec<String> {
        self.created.map(RefCell::into_inner).unwrap_or_default()
    }

    fn parse_error(&self, _: Cow<'static, str>) {}

    fn get_document(&self) -> Rc<QualName> {
        Rc::clone(&self.document)
    }

    fn elem_name<'a>(&'a self, target: &'a Rc<QualName>) -> &'a QualName {
        target
    }

    fn create_element(&self, name: QualName, _: Vec<Attribute>, _: ElementFlags) -> Rc<QualName> {
        if let Some(created) = &self.created {
            created.borrow_mut().push(name.local.to_string());
        }
        Rc::new(name)
    }

    fn create_comment(&self, _: StrTendril) -> Rc<QualName> {
        Rc::new(unnamed())
    }

    fn create_pi(&self, _: StrTendril, _: StrTendril) -> Rc<QualName> {
        Rc::new(unnamed())
    }

    fn append(&self, _: &Rc<QualName>, _: NodeOrText<Rc<QualName>>) {}

    fn append_based_on_parent_node(
        &self,
        _: &Rc<QualName>,
        _: &Rc<QualName>,
        _: NodeOrText<Rc<QualName>>,
    ) {
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {}

    fn get_template_contents(&self, target: &Rc<QualName>) -> Rc<QualName> {
        Rc::clone(target)
    }

    fn same_node(&self, x: &Rc<QualName>, y: &Rc<QualName>) -> bool {
        Rc::ptr_eq(x, y)
    }

    fn set_quirks_mode(&self, _: QuirksMode) {}

    fn append_before_sibling(&self, _: &Rc<QualName>, _: NodeOrText<Rc<QualName>>) {}

    fn add_attrs_if_missing(&self, _: &Rc<QualName>, _: Vec<Attribute>) {}

    fn remove_from_parent(&self, _: &Rc<QualName>) {}

    fn reparent_children(&self, _: &Rc<QualName>, _: &Rc<QualName>) {}
}

/// The names of the elements the HTML parser creates for `html` as a whole
/// document, as a browser would.
#[cfg(test)]
pub(super) fn element_names(html: &str) -> Vec<String> {
    let names = Names {
        created: Some(RefCell::default()),
        ..Names::default()
    };
    html5ever::parse_document(names, ParseOpts::default()).one(StrTendril::from_slice(html))
}

#[cfg(test)]
mod tests {
    use super::deeper_than;

    fn nested(open: &str, close: &str, depth: usize) -> String {
        format!("{}x{}", open.repeat(depth), close.repeat(depth))
    }

    #[test]
    fn counts_elements_that_stay_open() {
        assert!(!deeper_than(&nested("<div>", "</div>", 200), 256));
        assert!(deeper_than(&nested("<div>", "</div>", 300), 256));
        assert!(deeper_than(&"<div>".repeat(300), 256));
        // Deep in the middle of one stretch the parser reads at once.
        assert!(deeper_than(&nested("<b>", "</b>", 400), 256));
    }

    #[test]
    fn tags_the_parser_closes_itself_do_not_add_up() {
        // Each <p> closes the one before it, and each <li> the one before.
        assert!(!deeper_than(&"<p>text".repeat(10_000), 256));
        assert!(!deeper_than(
            &format!("<ul>{}</ul>", "<li>item".repeat(10_000)),
            256
        ));
        assert!(!deeper_than(&"<b>bold</b> <i>it</i> ".repeat(10_000), 256));
        assert!(!deeper_than(
            &"<table><tr><td>cell</td></tr></table>".repeat(5_000),
            256
        ));
    }

    #[test]
    fn end_tags_the_parser_ignores_do_not_hide_depth() {
        // A </span> above an open <div> is ignored, so both stay open.
        assert!(deeper_than(&"<span><div></span>".repeat(200), 256));
        // Formatting elements a block's end tag closed stay in the list the
        // parser opens them again from.
        let bold = (0..300)
            .map(|n| format!("<b id=\"{n}\">"))
            .collect::<String>();
        assert!(deeper_than(&format!("<p>{bold}</p>text"), 256));
    }

    #[test]
    fn stops_reading_deep_markup_early() {
        // Parsed whole, this would take the parser minutes.
        assert!(deeper_than(&nested("<div>", "</div>", 200_000), 256));
    }

    #[test]
    fn splits_chunks_on_character_boundaries() {
        let text = "é".repeat(10_000);
        assert!(!deeper_than(&format!("<div>{text}</div>"), 256));
    }
}
