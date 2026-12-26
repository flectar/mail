//! The words of a message with where each node's begin and end in them, and
//! the nodes that hold its end.

use super::super::lines;
use blitz_dom::{BaseDocument, LocalName, Node, NodeId, local_name};
use flectar_mail_core::repeated_text::{ComparedText, is_embedded, is_hidden, is_inline};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// The nodes that hold `end`, the end of the message as [`ComparedText`] has
/// it, and nothing else, if a section can take them.
pub(super) fn nodes(document: &BaseDocument, end: &str) -> Option<Vec<NodeId>> {
    let body = body(document)?;
    MessageText::of(document, body, &mut ()).nodes_of_end(document, body, end)
}

/// Goes along where the words of a message are read. A node's place is its
/// number in that order, and `at` how long the words are so far.
pub(super) trait Visit {
    fn open(&mut self, _place: usize, _id: NodeId, _node: &Node, _at: usize) {}
    fn close(&mut self, _at: usize) {}
    /// A line of a text as it is written, and where its first word begins.
    fn text(&mut self, _place: usize, _node: &Node, _line: &str, _word: Option<usize>) {}
    /// An element that isn't read, as no message shows it.
    fn left_out(&mut self, _place: usize, _node: &Node) {}
}

/// For whom the words are enough.
impl Visit for () {}

pub(super) fn body(document: &BaseDocument) -> Option<NodeId> {
    let mut found = None;
    document.visit(|id, node| {
        if found.is_none() && node.data.is_element_with_tag_name(&local_name!("body")) {
            found = Some(id);
        }
    });
    found
}

pub(super) fn tag(node: &Node) -> &str {
    node.element_data()
        .map_or("", |element| element.name.local.as_str())
}

/// Text, or an element that stands in a line of it.
fn in_line(node: &Node) -> bool {
    node.text_data().is_some() || is_inline(tag(node))
}

/// The text in an element, as it is written.
fn content(document: &BaseDocument, id: NodeId) -> String {
    let mut out = String::new();
    let mut nodes = vec![id];
    while let Some(node) = nodes.pop().and_then(|id| document.get_node(id)) {
        if let Some(text) = node.text_data() {
            out.push_str(&text.content);
        }
        nodes.extend(node.children.iter().rev());
    }
    out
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

/// A node, where its text begins and ends, and the place after all in it.
struct Placed {
    id: NodeId,
    from: usize,
    to: usize,
    next: usize,
}

/// The text of a message as the core compares it, with where each node's
/// begins and ends in it.
#[derive(Default)]
pub(super) struct MessageText {
    text: ComparedText,
    nodes: Vec<Placed>,
    /// The nodes without text so far, by their place in `nodes`.
    empty: Vec<usize>,
    /// Where each line's text begins, and whether it is one that programs
    /// write above a quote: "Ana wrote:", "From: Ana", or a title ruled off.
    lines: Vec<(usize, bool)>,
    new_line: bool,
    /// The first message shown inside this one, where its own text ends.
    embedded: Option<NodeId>,
}

impl MessageText {
    pub(super) fn of(document: &BaseDocument, body: NodeId, visit: &mut impl Visit) -> Self {
        let mut text = Self {
            new_line: true,
            ..Self::default()
        };
        text.collect(document, body, visit);
        text
    }

    pub(super) fn as_str(&self) -> &str {
        self.text.as_str()
    }

    /// The places of these nodes and of all in them, in order.
    pub(super) fn places(&self, ids: &[NodeId]) -> Vec<Range<usize>> {
        let ids: HashSet<NodeId> = ids.iter().copied().collect();
        let places = self.nodes.iter().enumerate();
        places
            .filter(|(_, node)| ids.contains(&node.id))
            .map(|(place, node)| place..node.next)
            .collect()
    }

    /// The place after all that the node at `place` holds.
    pub(super) fn after(&self, place: usize) -> usize {
        self.nodes.get(place).map_or(place, |node| node.next)
    }

    fn len(&self) -> usize {
        self.text.as_str().len()
    }

    /// The text goes on at `at`, in the nodes that are open.
    fn begin(&mut self, at: usize, words: &str) {
        for place in self.empty.drain(..) {
            self.nodes[place].from = at;
        }
        if std::mem::take(&mut self.new_line) {
            self.lines.push((at, words.trim_start().starts_with("--")));
        }
    }

    /// Returns false once a message shown inside this one begins.
    fn collect(&mut self, document: &BaseDocument, id: NodeId, visit: &mut impl Visit) -> bool {
        let Some(node) = document.get_node(id) else {
            return true;
        };
        let place = self.nodes.len();
        if let Some(text) = node.text_data() {
            self.add(id);
            let paragraphs = lines::hold(document, node);
            for line in text.content.split_inclusive('\n') {
                let word = self.text.push_text(line);
                if let Some(at) = word {
                    self.begin(at, line);
                }
                visit.text(place, node, line, word);
                if paragraphs {
                    if word.is_some()
                        && let Some((_, header)) = self.lines.last_mut()
                    {
                        *header |= line.contains([':', '：']);
                    }
                    if line.ends_with('\n') {
                        self.text.end_line();
                        self.new_line = true;
                    }
                }
            }
            if !paragraphs
                && self.nodes[place].from != usize::MAX
                && let Some((_, header)) = self.lines.last_mut()
            {
                *header |= text.content.contains([':', '：']);
            }
            self.end(place);
            return true;
        }
        if node.element_data().is_none() {
            return true;
        }
        if is_hidden(tag(node)) {
            self.add(id);
            visit.left_out(place, node);
            self.end(place);
            return true;
        }
        let attribute = |name: &str| node.data.attr(LocalName::from(name));
        if is_embedded(attribute("class")) {
            self.embedded = Some(id);
            return false;
        }
        self.add(id);
        let block = !in_line(node);
        self.new_line |= block;
        visit.open(place, id, node, self.len());
        let (opened, picture) = self
            .text
            .open(tag(node), attribute, || content(document, id));
        if let Some(at) = picture {
            self.begin(at, "");
        }
        let whole = node
            .children
            .iter()
            .all(|&child| self.collect(document, child, visit));
        self.text.close(opened);
        visit.close(self.len());
        self.new_line |= block;
        self.end(place);
        whole
    }

    /// A node begins, without text so far.
    fn add(&mut self, id: NodeId) {
        self.empty.push(self.nodes.len());
        self.nodes.push(Placed {
            id,
            from: usize::MAX,
            to: 0,
            next: 0,
        });
    }

    /// The node at `place` ends here.
    fn end(&mut self, place: usize) {
        let (len, next) = (self.len(), self.nodes.len());
        let node = &mut self.nodes[place];
        (node.to, node.next) = (len, next);
        if node.from == usize::MAX {
            node.from = len;
            self.empty.retain(|&open| open != place);
        }
    }

    /// The nodes that hold `end`, the message's end, and nothing else, if a
    /// section can take them.
    pub(super) fn nodes_of_end(
        &self,
        document: &BaseDocument,
        body: NodeId,
        end: &str,
    ) -> Option<Vec<NodeId>> {
        let start = self.text.as_str().strip_suffix(end)?.len();
        // A message that adds nothing to what it repeats shows all of it.
        let adds_something = self
            .lines
            .iter()
            .any(|&(line, header)| line < start && !header);
        if end.is_empty() || !adds_something {
            return None;
        }
        let holds_text: HashMap<NodeId, bool> = self
            .nodes
            .iter()
            .map(|node| (node.id, node.to > node.from))
            .collect();
        let holds_text = |id: NodeId| holds_text.get(&id).is_some_and(|&holds| holds);
        // The outermost node that begins there.
        let first = self
            .nodes
            .iter()
            .find(|node| node.id != body && node.from == start && node.to > start)?
            .id;
        let parent = document.get_node(first)?.parent?;
        let mut nodes = self.from(document, parent, first);
        if !holds_blocks(document.get_node(parent)?)
            || !starts_line(document, parent, first, holds_text)
        {
            return None;
        }
        // What the message repeats can go on outside the element it begins
        // in, in elements around that one.
        let mut inner = parent;
        while inner != body {
            let outer = document.get_node(inner)?.parent?;
            let later = self.from(document, outer, inner).split_off(1);
            if later.iter().any(|&id| holds_text(id)) {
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
}

/// Whether no text stands before `node` in its line.
fn starts_line(
    document: &BaseDocument,
    parent: NodeId,
    node: NodeId,
    holds_text: impl Fn(NodeId) -> bool,
) -> bool {
    let is = |id: NodeId, test: &dyn Fn(&Node) -> bool| document.get_node(id).is_some_and(test);
    if !is(node, &in_line) {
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
        .find(|&id| !is(id, &in_line) || holds_text(id))
        .is_none_or(|id| !is(id, &in_line))
}

/// The words of the whole message.
#[cfg(test)]
pub(super) fn words(document: &BaseDocument) -> String {
    body(document).map_or_else(String::new, |body| {
        MessageText::of(document, body, &mut ()).as_str().to_owned()
    })
}
