//! The message a reply repeats at its end folds behind a button, a section
//! like the sender's own ones (`super::details`), so a click, find in page
//! and links within the message open it. A quote that differs from the message,
//! or whose message isn't here, folds behind a button that says so.
//!
//! The core finds an earlier message of the conversation whose words the
//! message ends with ([`flectar_mail_core::repeated_text`]), and [`reading`]
//! whether the reader shows both alike. Then the end is found again here
//! in the document. It stays as it is where it can't be moved into a section
//! without changing how the message looks, and in a message that adds
//! nothing to it.

use super::{
    details,
    semantics::{left_out, visible},
};
use blitz_dom::{
    Attribute, BaseDocument, LocalName, Node, NodeId, QualName, local_name, qual_name,
};
use flectar_mail_core::repeated_text::{QuotedEnd, Quotes};
use std::{cell::RefCell, collections::HashSet, rc::Rc};

mod reading;
mod text;

pub(crate) use reading::shows_alike;

/// Marks the section made here. The sanitizer keeps no `data-` attribute of a
/// sender's, so a message can't carry one.
const ATTRIBUTE: &str = "data-repeated";
/// Its values for a quote that repeats a message, for one that has changes, and
/// for one whose message isn't here.
const VALUES: [&str; 3] = ["", "changed", "missing"];

thread_local! {
    /// The button's names in the UI language, by [`kind`].
    static NAMES: RefCell<[Rc<str>; 3]> = RefCell::new(
        [
            "Quoted text",
            "Quoted text with changes",
            "Quoted text that isn't in this conversation",
        ]
        .map(Rc::from),
    );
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

/// Every message was deleted, and new ones get their numbers.
pub(crate) fn forget_messages() {
    OPENED.take();
}

/// The UI language changed.
pub(crate) fn set_names<T: AsRef<str>>(names: [T; 3]) {
    NAMES.set(names.map(|name| Rc::from(name.as_ref())));
}

/// The name of the button that opens `section`.
pub(super) fn name(document: &BaseDocument, section: NodeId) -> Rc<str> {
    let kind = document.get_node(section).map_or(0, kind);
    NAMES.with_borrow(|names| Rc::clone(&names[kind]))
}

/// What the section's quote is, by its number in [`VALUES`].
fn kind(section: &Node) -> usize {
    let value = section.data.attr(LocalName::from(ATTRIBUTE));
    let kind = VALUES.iter().position(|&known| Some(known) == value);
    kind.unwrap_or_default()
}

/// The quote that a message ends with, and whether it opens with that shown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Repeated {
    pub(crate) end: Option<QuotedEnd>,
    pub(crate) open: bool,
}

/// Fold the quote that the message ends with.
pub(super) fn prepare(document: &mut BaseDocument, repeated: &Repeated) {
    let Some(end) = &repeated.end else {
        return;
    };
    let Some(nodes) = text::nodes(document, &end.words) else {
        return;
    };
    let kind = match end.quotes {
        Quotes::Same => 0,
        Quotes::Changed => 1,
        Quotes::NotHere => 2,
    };
    let mut mutator = document.mutate();
    let mut attributes = vec![Attribute {
        name: QualName::new(None, blitz_dom::ns!(), ATTRIBUTE.into()),
        value: VALUES[kind].to_owned(),
    }];
    if repeated.open {
        attributes.push(Attribute {
            name: qual_name!("open"),
            value: String::new(),
        });
    }
    let section = mutator.create_element(qual_name!("details", html), attributes);
    let summary = mutator.create_element(qual_name!("summary", html), Vec::new());
    // Three dots without a character among them, or words. The button's words
    // are the interface's and neither copied nor found with the message's.
    if end.quotes == Quotes::Same {
        let dots = [(); 3].map(|()| mutator.create_element(qual_name!("i", html), Vec::new()));
        mutator.append_children(summary, &dots);
    } else {
        let name = NAMES.with_borrow(|names| Rc::clone(&names[kind]));
        let words = mutator.create_element(qual_name!("b", html), Vec::new());
        let text = mutator.create_text_node(&name);
        mutator.append_children(words, &[text]);
        mutator.append_children(summary, &[words]);
    }
    mutator.append_children(section, &[summary]);
    mutator.insert_nodes_before(nodes[0], &[section]);
    mutator.append_children(section, &nodes);
}

/// Shows the end that folds, as after a change of the colors that it was
/// compared in.
pub(super) fn open(document: &mut BaseDocument) {
    if let Some(section) = section(document) {
        details::open_section(document, section);
    }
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

/// The element that holds the button's words, if it has any.
pub(super) fn words_of_button(document: &BaseDocument) -> Option<NodeId> {
    let summary = details::summary_of(document, section(document)?)?;
    let first = *document.get_node(summary)?.children.first()?;
    let words = document.get_node(first)?;
    is_words_of_button(document, words).then_some(first)
}

/// Whether an element holds the button's words. They are the interface's, so
/// they are neither read, copied nor found with the message's.
pub(super) fn is_words_of_button(document: &BaseDocument, node: &Node) -> bool {
    let parent = |node: &Node| document.get_node(node.parent?);
    node.data.is_element_with_tag_name(&local_name!("b"))
        && parent(node).is_some_and(|summary| {
            summary
                .data
                .is_element_with_tag_name(&local_name!("summary"))
                && parent(summary).is_some_and(is_repeated)
        })
}

impl super::GpuEmailRenderer {
    /// The button that opens the repeated end, where it shows.
    pub(crate) fn quote_button(&self) -> Option<crate::ReaderQuote> {
        let document = &self.email.as_ref()?.document;
        let index = details::sections(document)
            .into_iter()
            .position(|id| document.get_node(id).is_some_and(is_repeated))?;
        let summary = details::summary_of(document, section(document)?)?;
        // It can lie in a part that the sender hid or in a closed section.
        let hidden = document.node_chain(summary).into_iter().any(|id| {
            document.get_node(id).is_none_or(left_out)
                || details::hidden_by_closed_section(document, id)
        });
        let drawn = words_of_button(document).unwrap_or(summary);
        let node = document
            .get_node(drawn)
            .filter(|node| !hidden && visible(node))?;
        let origin = node.absolute_position(0.0, 0.0);
        let size = node.final_layout().size;
        let (_, open) = details::summarized_section(document, summary)?;
        Some(crate::ReaderQuote {
            shown: true,
            open,
            kind: kind(document.get_node(section(document)?)?) as i32,
            section: index as i32,
            x: origin.x * self.zoom,
            y: origin.y * self.zoom,
            width: size.width * self.zoom,
            height: size.height * self.zoom,
        })
    }
}

#[cfg(test)]
#[path = "quotes_tests.rs"]
mod tests;
