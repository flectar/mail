//! What a finger feels. UIKit plays it only on an iPhone with a motor for it,
//! and only if its user has that on.

use super::window::ui_view;
use crate::touch_feedback::Touch;
use objc2::rc::Retained;
use objc2::{ClassType, sel};
use objc2_ui_kit::{
    UIImpactFeedbackGenerator, UIImpactFeedbackStyle, UISelectionFeedbackGenerator,
};
use std::cell::OnceCell;

struct Generators {
    /// For what a finger holds, as in Apple's own example of a long press.
    held: Retained<UISelectionFeedbackGenerator>,
    /// For what snaps into place under it.
    armed: Retained<UIImpactFeedbackGenerator>,
}

impl Generators {
    /// They belong to the view a finger touches, which takes iOS 17.5.
    fn new(window: &slint::Window) -> Option<Self> {
        let made = sel!(feedbackGeneratorWithStyle:forView:);
        if !UIImpactFeedbackGenerator::class()
            .metaclass()
            .responds_to(made)
        {
            return None;
        }
        let view = ui_view(window)?;
        Some(Self {
            held: UISelectionFeedbackGenerator::feedbackGeneratorForView(&view),
            armed: UIImpactFeedbackGenerator::feedbackGeneratorWithStyle_forView(
                UIImpactFeedbackStyle::Light,
                &view,
            ),
        })
    }
}

thread_local! {
    static GENERATORS: OnceCell<Option<Generators>> = const { OnceCell::new() };
}

/// `TouchFeedback` starts with the time that UIKit's own recognizer takes.
pub(crate) fn hold_time(_window: &slint::Window) -> Option<std::time::Duration> {
    None
}

pub(crate) fn touch_feedback(window: &slint::Window, touch: Touch) {
    GENERATORS.with(|generators| {
        let Some(Generators { held, armed }) = generators.get_or_init(|| Generators::new(window))
        else {
            return;
        };
        match touch {
            Touch::Held => held.selectionChanged(),
            // The motor takes a moment to start.
            Touch::Begun => armed.prepare(),
            Touch::Armed(true) => armed.impactOccurred(),
            Touch::Armed(false) => {}
        }
    });
}
