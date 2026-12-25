//! The keyboard focus of forms and the questions over them, where Slint can't
//! say it by itself (ui/form-focus.slint).

use i_slint_core::input::FocusReason;
use i_slint_core::item_tree::{ItemRc, ItemWeak, ParentItemTraversalMode};
use i_slint_core::items::Clip;
use i_slint_core::window::WindowInner;
use slint::{ComponentHandle, Global};
use std::cell::RefCell;
use std::rc::Rc;

/// Whether nothing around the control is hidden. It may be scrolled out of
/// view, where it still takes the keys and scrolls back in as they come.
fn shown(item: &ItemRc) -> bool {
    let mut around = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(parent) = around {
        if parent.downcast::<Clip>().is_some_and(|clip| {
            let clip = clip.as_pin_ref();
            clip.is_visibility_clip() && clip.clip()
        }) {
            return false;
        }
        around = parent.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    true
}

/// Serves the forms of one window. Each window has a `FormFocus` of its own.
pub fn connect<Window>(window: &Window)
where
    Window: ComponentHandle + 'static,
    for<'a> crate::FormFocus<'a>: Global<'a, Window>,
{
    let forms = window.global::<crate::FormFocus>();
    forms.set_on_screen_keyboard(cfg!(mobile));
    let weak = window.as_weak();
    forms.on_step_back(move || {
        if let Some(window) = weak.upgrade() {
            WindowInner::from_pub(window.window()).focus_previous_item();
        }
    });
    let weak = window.as_weak();
    forms.on_finish_word(move || {
        weak.upgrade()
            .is_some_and(|window| crate::input_method::finish_word(window.window()))
    });
    // One question can open over another.
    let left = Rc::new(RefCell::new(Vec::<ItemWeak>::new()));
    let weak = window.as_weak();
    forms.on_question_opened({
        let left = left.clone();
        move || {
            let focused = weak.upgrade().map(|window| {
                WindowInner::from_pub(window.window())
                    .focus_item
                    .borrow()
                    .clone()
            });
            let mut left = left.borrow_mut();
            left.push(focused.unwrap_or_default());
            left.len() as i32 - 1
        }
    });
    let weak = window.as_weak();
    forms.on_question_closed(move |place, give_back| {
        // With it go those over it that closed without a word.
        let item = {
            let mut left = left.borrow_mut();
            let place = usize::try_from(place).map_or(left.len(), |place| place.min(left.len()));
            left.drain(place..).next()
        };
        if give_back
            && let Some(window) = weak.upgrade()
            && let Some(item) = item.and_then(|item| item.upgrade())
            && shown(&item)
        {
            // As from a menu, so that a field keeps its selection and a button
            // shows its focus only if it did before.
            WindowInner::from_pub(window.window()).set_focus_item(
                &item,
                true,
                FocusReason::PopupActivation,
            );
        }
    });
}
