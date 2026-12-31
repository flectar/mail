//! The message a reply repeats at its end folds behind a button, a section
//! like the sender's own ones (`super::details`), so a click, find in page
//! and links within the message open it.
//!
//! The core finds an earlier message of the conversation whose words the
//! message ends with ([`flectar_mail_core::repeated_text`]), and [`reading`]
//! whether the reader shows both alike. Only then the end is found again here
//! in the document. It stays as it is where it can't be moved into a section
//! without changing how the message looks, and in a message that adds
//! nothing to it.

use super::{
    details,
    semantics::{left_out, visible},
};
use blitz_dom::{Attribute, BaseDocument, LocalName, Node, NodeId, QualName, qual_name};
use std::{cell::RefCell, collections::HashSet, rc::Rc, sync::Arc};

mod reading;
mod text;

pub(crate) use reading::shows_alike;

/// Marks the section made here. The sanitizer keeps no `data-` attribute of a
/// sender's, so a message can't carry one.
const ATTRIBUTE: &str = "data-repeated";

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

/// Every message was deleted, and new ones get their numbers.
pub(crate) fn forget_messages() {
    OPENED.take();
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
    pub(crate) end: Option<Arc<str>>,
    pub(crate) open: bool,
}

/// Fold the end of the message that repeats an earlier one.
pub(super) fn prepare(document: &mut BaseDocument, repeated: &Repeated) {
    let Some(end) = repeated.end.as_deref() else {
        return;
    };
    let Some(nodes) = text::nodes(document, end) else {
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
        let node = document
            .get_node(summary)
            .filter(|node| !hidden && visible(node))?;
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

#[cfg(test)]
#[path = "quotes_tests.rs"]
mod tests;
