//! The message a reply repeats at its end folds behind a button, a section
//! like the sender's own ones (`super::details`), so a click, find in page
//! and links within the message open it.
//!
//! What may fold is up to the core, which finds the end of the message that
//! repeats an earlier message of the conversation
//! ([`flectar_mail_core::repeated_text`]). Here that end is found again in
//! the document. It stays as it is where it can't be moved into a section
//! without changing how the message looks, and in a message that adds
//! nothing to it.

use super::{details, semantics::visible};
use blitz_dom::{
    Attribute, BaseDocument, LocalName, Node, NodeId, QualName, local_name, qual_name,
};
use flectar_mail_core::repeated_text::{ComparedText, EMBEDDED_CLASS};
use std::{cell::RefCell, collections::HashSet, rc::Rc, sync::Arc};

/// Marks the section made here. The sanitizer keeps no `data-` attribute of a
/// sender's, so a message can't carry one.
const ATTRIBUTE: &str = "data-repeated";

/// A shorter end folds only as a quote the sender marked as one: a reply can
/// end with a word that its message starts with.
const SHORTEST_UNMARKED: usize = 24;

thread_local! {
    /// The button's name in the UI language.
    static NAME: RefCell<Rc<str>> = RefCell::new(Rc::from("Quoted text"));
    /// The messages whose repeated end the user opened, for this session, so
    /// that it stays open when a message is laid out again.
    static OPENED: RefCell<HashSet<i32>> = RefCell::new(HashSet::new());
}

pub(crate) fn is_opened(message_id: i32) -> bool {
    OPENED.with_borrow(|opened| opened.contains(&message_id))
}

pub(crate) fn set_opened(message_id: i32, open: bool) {
    OPENED.with_borrow_mut(|opened| {
        if open {
            opened.insert(message_id);
        } else {
            opened.remove(&message_id);
        }
    });
}

/// The UI language changed.
pub(crate) fn set_name(name: &str) {
    NAME.with(|current| *current.borrow_mut() = Rc::from(name));
}

pub(super) fn name() -> Rc<str> {
    NAME.with(|name| name.borrow().clone())
}

/// What a message repeats, and whether it opens with that shown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Repeated {
    pub(crate) ends: Vec<Arc<str>>,
    pub(crate) open: bool,
}

/// Fold the end of the message that repeats an earlier one.
pub(super) fn prepare(document: &mut BaseDocument, repeated: &Repeated) {
    if repeated.ends.is_empty() {
        return;
    }
    let Some(body) = body(document) else {
        return;
    };
    let text = MessageText::of(document, body);
    let Some(nodes) = repeated
        .ends
        .iter()
        .find_map(|end| text.nodes_of_end(document, body, end))
    else {
        return;
    };
    let mut mutator = document.mutate();
    let mut attributes = vec![Attribute {
        name: QualName::new(None, blitz_dom::ns!(), ATTRIBUTE.into()),
        value: String::new(),
    }];
    if repeated.open {
        attributes.push(Attribute {
            name: qual_name!("open"),
            value: String::new(),
        });
    }
    let section = mutator.create_element(qual_name!("details", html), attributes);
    let summary = mutator.create_element(qual_name!("summary", html), Vec::new());
    // Three dots without a character among them, as the button's words are
    // the interface's and neither copied nor found with the message's.
    let dots = [(); 3].map(|()| mutator.create_element(qual_name!("i", html), Vec::new()));
    mutator.append_children(summary, &dots);
    mutator.append_children(section, &[summary]);
    mutator.insert_nodes_before(nodes[0], &[section]);
    mutator.append_children(section, &nodes);
}

/// The section made here, if the message has one.
pub(super) fn section(document: &BaseDocument) -> Option<NodeId> {
    details::sections(document)
        .into_iter()
        .find(|&id| document.get_node(id).is_some_and(is_repeated))
}

pub(super) fn is_repeated(node: &Node) -> bool {
    node.data.attr(LocalName::from(ATTRIBUTE)).is_some()
}

impl super::GpuEmailRenderer {
    /// The button that opens the repeated end, where it shows.
    pub(crate) fn quote_button(&self) -> Option<crate::ReaderQuote> {
        let document = &self.email.as_ref()?.document;
        let index = details::sections(document)
            .into_iter()
            .position(|id| document.get_node(id).is_some_and(is_repeated))?;
        let summary = details::summary_of(document, section(document)?)?;
        let node = document.get_node(summary).filter(|node| visible(node))?;
        let origin = node.absolute_position(0.0, 0.0);
        let size = node.final_layout().size;
        let (_, open) = details::summarized_section(document, summary)?;
        Some(crate::ReaderQuote {
            shown: true,
            open,
            section: index as i32,
            x: origin.x * self.zoom,
            y: origin.y * self.zoom,
            width: size.width * self.zoom,
            height: size.height * self.zoom,
        })
    }
}

fn body(document: &BaseDocument) -> Option<NodeId> {
    let mut found = None;
    document.visit(|id, node| {
        if found.is_none() && node.data.is_element_with_tag_name(&local_name!("body")) {
            found = Some(id);
        }
    });
    found
}

fn tag(node: &Node) -> &str {
    node.element_data()
        .map_or("", |element| element.name.local.as_str())
}

/// Elements that stand in a line of text.
fn is_inline(node: &Node) -> bool {
    node.text_data().is_some()
        || matches!(
            tag(node),
            "a" | "abbr"
                | "b"
                | "big"
                | "cite"
                | "code"
                | "del"
                | "em"
                | "font"
                | "i"
                | "img"
                | "ins"
                | "label"
                | "mark"
                | "q"
                | "s"
                | "small"
                | "span"
                | "strike"
                | "strong"
                | "sub"
                | "sup"
                | "time"
                | "tt"
                | "u"
        )
}

/// Elements that hold blocks of any kind, among which a section can stand.
fn holds_blocks(node: &Node) -> bool {
    matches!(
        tag(node),
        "body"
            | "div"
            | "blockquote"
            | "section"
            | "article"
            | "main"
            | "center"
            | "td"
            | "th"
            | "li"
            | "form"
            | "address"
    )
}

/// The text of a message as the core compares it, with where each node's
/// begins and ends in it.
#[derive(Default)]
struct MessageText {
    text: ComparedText,
    nodes: Vec<(NodeId, usize, usize)>,
    /// Where each line begins, and whether it has a colon.
    lines: Vec<(usize, bool)>,
    /// The first message shown inside this one, where its own text ends.
    embedded: Option<NodeId>,
}

impl MessageText {
    fn of(document: &BaseDocument, body: NodeId) -> Self {
        let mut text = Self::default();
        text.lines.push((0, false));
        text.collect(document, body);
        text
    }

    fn len(&self) -> usize {
        self.text.as_str().len()
    }

    fn new_line(&mut self) {
        let at = self.len();
        match self.lines.last_mut() {
            Some((start, _)) if *start == at => {}
            _ => self.lines.push((at, false)),
        }
    }

    /// Returns false once a message shown inside this one begins.
    fn collect(&mut self, document: &BaseDocument, id: NodeId) -> bool {
        let Some(node) = document.get_node(id) else {
            return true;
        };
        if matches!(
            tag(node),
            "head" | "style" | "script" | "title" | "template"
        ) {
            return true;
        }
        if node.data.attr(local_name!("class")).is_some_and(|classes| {
            classes
                .split_ascii_whitespace()
                .any(|c| c == EMBEDDED_CLASS)
        }) {
            self.embedded = Some(id);
            return false;
        }
        let place = self.nodes.len();
        self.nodes.push((id, self.len(), usize::MAX));
        let block = !is_inline(node);
        if block {
            self.new_line();
        }
        if let Some(text) = node.text_data() {
            self.text.push_text(&text.content);
            if let Some((_, colon)) = self.lines.last_mut() {
                *colon |= text.content.contains([':', '：']);
            }
        }
        if tag(node) == "img" {
            self.text
                .push_picture(node.data.attr(local_name!("alt")).unwrap_or_default());
        }
        let whole = node
            .children
            .iter()
            .all(|&child| self.collect(document, child));
        if block {
            self.new_line();
        }
        self.nodes[place].2 = self.len();
        whole
    }

    fn span(&self, id: NodeId) -> Option<(usize, usize)> {
        self.nodes
            .iter()
            .find(|&&(node, ..)| node == id)
            .map(|&(_, start, end)| (start, end))
    }

    /// The nodes that hold `end`, the message's end, and nothing else, if a
    /// section can take them.
    fn nodes_of_end(
        &self,
        document: &BaseDocument,
        body: NodeId,
        end: &str,
    ) -> Option<Vec<NodeId>> {
        let start = self.text.as_str().strip_suffix(end)?.len();
        // A message that adds nothing to what it repeats shows all of it:
        // before it is no text, or only lines such as "Ana wrote:" and
        // "From: Ana".
        let adds_something = self
            .lines
            .iter()
            .enumerate()
            .take_while(|&(_, &(line, _))| line < start)
            .any(|(index, &(line, colon))| {
                let next = self.lines.get(index + 1).map_or(self.len(), |next| next.0);
                next > line && !colon
            });
        if end.is_empty() || !adds_something {
            return None;
        }
        // The outermost node that begins there.
        let first = self
            .nodes
            .iter()
            .find(|&&(id, from, to)| id != body && from == start && to > start)?
            .0;
        let parent = document.get_node(first)?.parent?;
        if end.len() < SHORTEST_UNMARKED
            && !document.node_chain(first).iter().any(|&id| {
                document
                    .get_node(id)
                    .is_some_and(|node| tag(node) == "blockquote")
            })
        {
            return None;
        }
        let mut nodes = self.from(document, parent, first);
        if !holds_blocks(document.get_node(parent)?) || !self.starts_line(document, parent, first) {
            return None;
        }
        // What the message repeats can go on outside the element it begins
        // in, in elements around that one.
        let mut inner = parent;
        while inner != body {
            let outer = document.get_node(inner)?.parent?;
            let later = self.from(document, outer, inner).split_off(1);
            if later
                .iter()
                .any(|&id| self.span(id).is_some_and(|(from, to)| to > from))
            {
                if matches!(tag(document.get_node(inner)?), "td" | "th" | "li")
                    || !holds_blocks(document.get_node(outer)?)
                {
                    return None;
                }
                nodes.extend(later);
            }
            inner = outer;
        }
        // A message shown inside this one is never folded with it.
        let folds_embedded = self
            .embedded
            .is_some_and(|id| document.node_chain(id).iter().any(|id| nodes.contains(id)));
        (!folds_embedded).then_some(nodes)
    }

    /// `first` and the children of `parent` after it, without a message shown
    /// inside this one.
    fn from(&self, document: &BaseDocument, parent: NodeId, first: NodeId) -> Vec<NodeId> {
        document
            .get_node(parent)
            .map(|node| {
                node.children
                    .iter()
                    .copied()
                    .skip_while(|&id| id != first)
                    .take_while(|&id| Some(id) != self.embedded)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether no text stands before `node` in its line.
    fn starts_line(&self, document: &BaseDocument, parent: NodeId, node: NodeId) -> bool {
        let is = |id: NodeId, test: &dyn Fn(&Node) -> bool| document.get_node(id).is_some_and(test);
        if !is(node, &is_inline) {
            return true;
        }
        let Some(parent) = document.get_node(parent) else {
            return false;
        };
        parent
            .children
            .iter()
            .rev()
            .skip_while(|&&id| id != node)
            .skip(1)
            .copied()
            .find(|&id| !is(id, &is_inline) || self.span(id).is_some_and(|(from, to)| to > from))
            .is_none_or(|id| !is(id, &is_inline))
    }
}

#[cfg(test)]
#[path = "quotes_tests.rs"]
mod tests;
