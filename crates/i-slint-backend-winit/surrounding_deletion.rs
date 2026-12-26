//! `Ime::DeleteSurrounding` and the text that takes its place, as one edit.
//!
//! winit gives an input method's replacement as a deletion and then a commit. As two edits it
//! takes two steps to undo in the message, and the application sees the text without what is
//! replaced, where a style chosen for the next letters gets lost. A `TextInput`'s own undo still
//! takes two steps, as for any text typed over a selection.

use i_slint_core::SharedString;
use i_slint_core::input::{InternalKeyEvent, KeyEvent, KeyEventType};
use i_slint_core::item_tree::ItemWeak;
use i_slint_core::items::TextInput;
use i_slint_core::window::WindowInner;
use std::cell::RefCell;
use std::ops::Range;

/// Keeps a deletion for the commit that follows it.
#[derive(Default)]
pub(crate) struct SurroundingDeletion {
    kept: RefCell<Option<Kept>>,
}

struct Kept {
    /// What the replaced range counts in. It is of no use in another field, text or selection.
    field: Field,
    /// In bytes from the cursor.
    range: Range<i32>,
}

impl Kept {
    /// Whether `text` is what stands right before the cursor already.
    fn is_replaced_by(&self, text: &str) -> bool {
        let Field {
            text: whole,
            cursor,
            selection,
            ..
        } = &self.field;
        self.range.end == 0
            && selection.0 == selection.1
            && whole[..*cursor].ends_with(text)
            && self.range.start == -(text.len() as i32)
    }
}

/// The focused text input as the input method saw it.
#[derive(PartialEq)]
struct Field {
    item: ItemWeak,
    text: SharedString,
    cursor: usize,
    selection: (usize, usize),
}

impl Field {
    fn focused(window: &WindowInner) -> Option<Self> {
        let item = window.focus_item.borrow().clone();
        let input = item.upgrade()?.downcast::<TextInput>()?;
        let input = input.as_pin_ref();
        let text = input.text();
        let cursor = input.cursor_position(&text);
        let selection = input.selection_anchor_and_cursor();
        Some(Self {
            item,
            text,
            cursor,
            selection,
        })
    }
}

impl SurroundingDeletion {
    /// Keeps the deletion of these bytes around the selection, together with the selection.
    pub(crate) fn keep(&self, window: &WindowInner, before_bytes: usize, after_bytes: usize) {
        let kept = Field::focused(window).and_then(|field| {
            let (start, end) = field.selection;
            let start = start.saturating_sub(before_bytes);
            let end = end.saturating_add(after_bytes).min(field.text.len());
            let cursor = field.cursor as i32;
            (field.text.is_char_boundary(start) && field.text.is_char_boundary(end)).then(|| Kept {
                field,
                range: start as i32 - cursor..end as i32 - cursor,
            })
        });
        self.kept.replace(kept);
    }

    /// The event for a commit, which replaces what the deletion before it took. None if that is the
    /// same text: an input method puts a finished syllable in again before the key that ends it.
    pub(crate) fn commit(
        &self,
        window: &WindowInner,
        text: SharedString,
    ) -> Option<InternalKeyEvent> {
        let kept = self.take(window);
        if kept.as_ref().is_some_and(|kept| kept.is_replaced_by(&text)) {
            return None;
        }
        let mut key_event = KeyEvent::default();
        key_event.text = text;
        Some(InternalKeyEvent {
            event_type: KeyEventType::CommitComposition,
            key_event,
            replacement_range: kept.map(|kept| kept.range),
            ..Default::default()
        })
    }

    /// The event for a deletion that no commit followed. An empty commit with a replacement range
    /// deletes the range.
    pub(crate) fn delete(&self, window: &WindowInner) -> Option<InternalKeyEvent> {
        self.take(window).map(|kept| InternalKeyEvent {
            event_type: KeyEventType::CommitComposition,
            replacement_range: Some(kept.range),
            ..Default::default()
        })
    }

    pub(crate) fn is_kept(&self) -> bool {
        self.kept.borrow().is_some()
    }

    fn take(&self, window: &WindowInner) -> Option<Kept> {
        let kept = self.kept.take()?;
        (Field::focused(window)? == kept.field).then_some(kept)
    }
}
