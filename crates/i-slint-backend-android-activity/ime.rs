// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use i_slint_common::unicode_utils::utf16_offset_to_byte_offset_clamped;
use i_slint_core::SharedString;
use i_slint_core::api::Window;
use i_slint_core::input::{InternalKeyEvent, KeyEvent, KeyEventType};
use i_slint_core::items::TextInput;
use i_slint_core::platform::WindowEvent;
use i_slint_core::window::WindowInner;

/// Text, selection and composing region in UTF-16 offsets, as the Java side's editable holds them.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ImeEditState {
    pub(crate) text: String,
    pub(crate) cursor: i32,
    pub(crate) anchor: i32,
    /// `(-1, -1)` without a composing region
    pub(crate) composing: (i32, i32),
}

impl ImeEditState {
    pub(crate) fn new(
        text: String,
        cursor: i32,
        anchor: i32,
        composing_start: i32,
        composing_end: i32,
    ) -> Self {
        let composing = if composing_start >= 0 && composing_start < composing_end {
            (composing_start, composing_end)
        } else {
            (-1, -1)
        };
        Self {
            text,
            cursor,
            anchor,
            composing,
        }
    }

    /// Android composes a range of the editable text, independently of the selection.
    /// Keep that text in the field so a key sees the same cursor as the input method.
    pub(crate) fn apply(&self, window: &Window, text_changed: bool) {
        let cursor = utf16_offset_to_byte_offset_clamped(&self.text, self.cursor as usize);
        let anchor = utf16_offset_to_byte_offset_clamped(&self.text, self.anchor as usize);
        let selection = Some((cursor, anchor));
        let edit = |text: SharedString, replacement_range, selection: Option<(usize, usize)>| {
            let mut key_event = KeyEvent::default();
            key_event.text = text;
            let event = InternalKeyEvent {
                event_type: KeyEventType::CommitComposition,
                replacement_range,
                cursor_position: selection.map(|(cursor, _)| cursor as i32),
                anchor_position: selection.map(|(_, anchor)| anchor as i32),
                key_event,
                ..Default::default()
            };
            window.dispatch_event(WindowEvent::internal(event));
        };

        let inner = WindowInner::from_pub(window);
        let Some(item) = inner.focus_item.borrow().upgrade() else {
            return;
        };
        let Some(input) = item.downcast::<TextInput>() else {
            if text_changed {
                edit(
                    self.text.as_str().into(),
                    Some(i32::MIN..i32::MAX),
                    selection,
                );
            }
            return;
        };
        let input = input.as_pin_ref();
        if input.read_only() {
            return;
        }
        let current = input.text();
        if current == self.text.as_str() {
            // Moving the selection or finishing composition alone mustn't report an edit.
            input.set_selection_offsets(
                &inner.window_adapter(),
                &item,
                anchor as i32,
                cursor as i32,
            );
            return;
        }

        // A key can reach Slint before the IME finishes composing. If Android only
        // moved a range, its older copy of the text mustn't undo the key.
        if !text_changed {
            return;
        }

        let (start, current_end, new_end) = changed_range(&current, &self.text);
        let old_cursor = input.cursor_position(&current);
        let relative = |pos: usize| (pos as i64 - old_cursor as i64) as i32;
        let range = Some(relative(start)..relative(current_end));
        if start == new_end {
            // A deletion only reports `edited` when it places the cursor itself.
            edit(SharedString::default(), range, None);
            if (cursor, anchor) != (start, start) {
                edit(SharedString::default(), None, selection);
            }
        } else {
            edit(self.text[start..new_end].into(), range, selection);
        }
    }
}

fn changed_range(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let mut suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(old.len().min(new.len()) - start)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    (start, old.len() - suffix, new.len() - suffix)
}
