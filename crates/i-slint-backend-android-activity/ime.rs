// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use i_slint_common::unicode_utils::utf16_offset_to_byte_offset_clamped;
use i_slint_core::SharedString;
use i_slint_core::api::Window;
use i_slint_core::input::{InternalKeyEvent, KeyEvent, KeyEventType};
use i_slint_core::items::{InputType, TextInput};
use i_slint_core::platform::WindowEvent;
use i_slint_core::window::WindowInner;

/// Text and selection in UTF-16 offsets, as the Java side's editable holds them. Only that side
/// knows the composing region, which belongs to the input method.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ImeEditState {
    pub(crate) text: String,
    pub(crate) cursor: i32,
    pub(crate) anchor: i32,
}

impl ImeEditState {
    pub(crate) fn new(text: String, cursor: i32, anchor: i32) -> Self {
        Self {
            text,
            cursor,
            anchor,
        }
    }

    /// Android composes a range of the editable text, independently of the selection.
    /// Keep that text in the field so a key sees the same cursor as the input method.
    pub(crate) fn apply(&self, window: &Window, text_changed: bool) {
        let mut cursor = utf16_offset_to_byte_offset_clamped(&self.text, self.cursor as usize);
        let mut anchor = utf16_offset_to_byte_offset_clamped(&self.text, self.anchor as usize);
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
                    Some((cursor, anchor)),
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
            // Moving the selection alone mustn't report an edit.
            input.set_selection_offsets(
                &inner.window_adapter(),
                &item,
                anchor as i32,
                cursor as i32,
            );
            return;
        }

        // A key can reach Slint before Android's copy of the text has it. If the IME
        // only moved the selection there, that older copy mustn't undo the key.
        if !text_changed {
            return;
        }

        let (start, current_end, new_end) = changed_range(&current, &self.text);
        let old_cursor = input.cursor_position(&current);
        let relative = |pos: usize| (pos as i64 - old_cursor as i64) as i32;
        let range = Some(relative(start)..relative(current_end));
        let mut inserted = self.text[start..new_end].to_string();
        if input.input_type() == InputType::Number {
            inserted.retain(|character| character.is_ascii_digit());
        }
        // Like Android's own fields for numbers, this leaves out what isn't a digit. The input
        // method still has it, until the cursor is placed and the text goes back to it.
        let refused = start + inserted.len() != new_end;
        if refused {
            cursor = start + inserted.len();
            anchor = cursor;
        }
        if inserted.is_empty() {
            // A deletion only reports `edited` when it places the cursor itself.
            edit(SharedString::default(), range, None);
            if refused || (cursor, anchor) != (start, start) {
                edit(SharedString::default(), None, Some((cursor, anchor)));
            }
        } else {
            edit(inserted.into(), range, Some((cursor, anchor)));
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
