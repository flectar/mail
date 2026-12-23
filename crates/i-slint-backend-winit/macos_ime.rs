//! winit on macOS ignores ImePurpose::Password. Disabling the input method
//! clears the last field's text and makes selectedRange report no cursor.

use i_slint_core::items::InputType;
use i_slint_core::window::{InputMethodProperties, InputMethodRequest};
use std::cell::Cell;

#[derive(Default)]
pub(crate) struct InputMethod {
    allowed: Cell<bool>,
}

impl InputMethod {
    pub(crate) fn allowed(&self) -> bool {
        self.allowed.get()
    }

    pub(crate) fn filter(&self, request: InputMethodRequest) -> InputMethodRequest {
        use InputMethodRequest::{Disable, Enable, Update};

        let allowed = match &request {
            Enable(props) => accepts_input_method(props),
            // A cursor or text update alone must never re-enable the input method.
            Update(props) => self.allowed() && accepts_input_method(props),
            _ => false,
        };
        self.allowed.set(allowed);
        if allowed { request } else { Disable }
    }
}

fn accepts_input_method(props: &InputMethodProperties) -> bool {
    // A revealed password is a single-line text field that still opts out
    // of both correction and completion.
    match props.input_type {
        InputType::Password => false,
        InputType::Text if props.single_line => {
            let hints = &props.input_method_hints;
            hints.auto_correct || hints.auto_complete
        }
        _ => true,
    }
}
