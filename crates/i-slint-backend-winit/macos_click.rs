//! On a Mac a click with the left button is a secondary click while Control is
//! held, as one with the right button is. AppKit and winit report the left
//! button and leave the rest to the toolkit (rust-windowing/winit#4469).

use i_slint_core::items::PointerEventButton;
use std::cell::Cell;

#[derive(Default)]
pub(crate) struct ControlClick {
    control: Cell<bool>,
    /// The left button went down with Control. It comes up as the same button,
    /// whether Control is still held by then or not.
    secondary: Cell<bool>,
}

impl ControlClick {
    pub(crate) fn set_control(&self, held: bool) {
        self.control.set(held);
    }

    /// The button that the left one stands for as it goes down or comes up.
    pub(crate) fn left_button(&self, down: bool) -> PointerEventButton {
        if down {
            self.secondary.set(self.control.get());
        }
        match self.secondary.get() {
            true => PointerEventButton::Right,
            false => PointerEventButton::Left,
        }
    }
}
