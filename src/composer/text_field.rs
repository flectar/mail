//! The composer's text field, which its document follows.

use i_slint_core::{item_tree::ItemRc, items::TextInput, window::WindowInner};

/// The text field with the focus, as it is now.
pub(super) struct FocusedField {
    item: ItemRc,
    /// Where its selection starts and where its cursor is, in bytes of its text.
    pub(super) selection: (i32, i32),
    /// An input method hasn't finished the word it types there.
    pub(super) unfinished: bool,
}

/// The field with the focus, when it is one of several lines that holds `text`.
pub(super) fn field_with(window: &slint::Window, text: &str) -> Option<FocusedField> {
    let focused = WindowInner::from_pub(window).focus_item.borrow().upgrade();
    let item = focused?;
    let field = item.downcast::<TextInput>()?;
    let field = field.as_pin_ref();
    if field.single_line() || field.text() != text {
        return None;
    }
    let selection = (
        field.anchor_position_byte_offset(),
        field.cursor_position_byte_offset(),
    );
    let unfinished = !field.preedit_text().is_empty();
    Some(FocusedField {
        item,
        selection,
        unfinished,
    })
}

impl FocusedField {
    /// Selects from `anchor` to `cursor`, which counts at once.
    pub(super) fn select(&self, window: &slint::Window, (anchor, cursor): (i32, i32)) {
        if let Some(field) = self.item.downcast::<TextInput>() {
            field.as_pin_ref().set_selection_offsets(
                &WindowInner::from_pub(window).window_adapter(),
                &self.item,
                anchor,
                cursor,
            );
        }
    }
}
