//! The keyboard focus of forms and the questions over them, where Slint can't
//! say it by itself (ui/form-focus.slint).

use i_slint_core::input::FocusReason;
use i_slint_core::item_tree::{ItemRc, ItemWeak, ParentItemTraversalMode};
use i_slint_core::items::{Clip, TextInput};
use i_slint_core::window::WindowInner;
use slint::{ComponentHandle, Global};
use std::cell::RefCell;
use std::rc::Rc;

/// Whether nothing around the control is hidden. It may be scrolled out of
/// view.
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

/// Gives the focus back to a control that had it.
fn return_to(window: &slint::Window, item: &ItemRc) {
    // As from a menu, so that a button shows its focus only if it did before.
    // Slint would pass over a control that is scrolled out of view for that,
    // and give the focus to another one.
    let reason = if item.is_visible() && item.downcast::<TextInput>().is_none() {
        FocusReason::PopupActivation
    } else {
        FocusReason::Programmatic
    };
    WindowInner::from_pub(window).set_focus_item(item, true, reason);
}

fn focused(window: &slint::Window) -> Option<ItemRc> {
    WindowInner::from_pub(window).focus_item.borrow().upgrade()
}

/// The forms and questions that took the focus, by the part of each that has
/// it as they open. All they hold is inside that part.
#[derive(Default)]
struct Opened(Vec<ItemWeak>);

impl Opened {
    fn add(&mut self, item: &ItemRc) {
        self.0.retain(|form| form.upgrade().is_some());
        if !self.hold(item) {
            self.0.push(item.downgrade());
        }
    }

    /// Whether the control is in one of them.
    fn hold(&self, item: &ItemRc) -> bool {
        let mut around = Some(item.clone());
        while let Some(item) = around {
            if self
                .0
                .iter()
                .any(|form| form.upgrade().as_ref() == Some(&item))
            {
                return true;
            }
            around = item.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        false
    }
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
    let opened = Rc::new(RefCell::new(Opened::default()));
    let weak = window.as_weak();
    forms.on_took_focus({
        let opened = opened.clone();
        move || {
            if let Some(item) = weak.upgrade().and_then(|window| focused(window.window())) {
                opened.borrow_mut().add(&item);
            }
        }
    });
    // The control that opened the form over the page.
    let opener = Rc::new(RefCell::new(ItemWeak::default()));
    // One question can open over another.
    let left = Rc::new(RefCell::new(Vec::<ItemWeak>::new()));
    let weak = window.as_weak();
    forms.on_question_opened({
        let (left, opened, opener) = (left.clone(), opened.clone(), opener.clone());
        move || {
            let item = weak.upgrade().and_then(|window| focused(window.window()));
            // It is over the page itself, so no form is open whose opener
            // still counts.
            if item
                .as_ref()
                .is_some_and(|item| !opened.borrow().hold(item))
            {
                opener.take();
            }
            let mut left = left.borrow_mut();
            // Those at the end whose control is gone are left from questions
            // that were taken away without closing.
            while left.last().is_some_and(|item| item.upgrade().is_none()) {
                left.pop();
            }
            left.push(item.map(|item| item.downgrade()).unwrap_or_default());
            left.len() as i32 - 1
        }
    });
    // The control a question gave the focus back to.
    let back = Rc::new(RefCell::new(ItemWeak::default()));
    let weak = window.as_weak();
    forms.on_question_closed({
        let back = back.clone();
        move |place, give_back| {
            // With it go those over it that closed without a word.
            let item = {
                let mut left = left.borrow_mut();
                let place =
                    usize::try_from(place).map_or(left.len(), |place| place.min(left.len()));
                left.drain(place..).next()
            };
            if give_back
                && let Some(window) = weak.upgrade()
                && let Some(item) = item.and_then(|item| item.upgrade())
                && shown(&item)
            {
                return_to(window.window(), &item);
                back.replace(item.downgrade());
            } else {
                back.take();
            }
        }
    });
    let weak = window.as_weak();
    forms.on_form_opened({
        let (opened, opener) = (opened.clone(), opener.clone());
        move || {
            if let Some(item) = weak.upgrade().and_then(|window| focused(window.window()))
                && !opened.borrow().hold(&item)
            {
                opener.replace(item.downgrade());
            }
        }
    });
    let weak = window.as_weak();
    forms.on_page_returned(move |to_opener| {
        let (opener, back) = (opener.take(), back.take());
        let Some(window) = weak.upgrade() else {
            return false;
        };
        let phone = window.global::<crate::FormFocus>().get_on_screen_keyboard();
        let window = window.window();
        // A question over the page gave the focus back by itself. One over a
        // form gave it to a field that goes with the form.
        if back.upgrade().is_some_and(|item| {
            shown(&item) && !opened.borrow().hold(&item) && focused(window) == Some(item)
        }) {
            return true;
        }
        // A form that goes away is still there with its focus until the window
        // is laid out again, so the focus alone doesn't say that it came back.
        if let Some(item) = opener.upgrade().filter(shown) {
            // A phone's keyboard doesn't come up again for a field that was
            // typed in before the form.
            if !to_opener || phone && item.downcast::<TextInput>().is_some() {
                return false;
            }
            return_to(window, &item);
            return true;
        }
        false
    });
    let weak = window.as_weak();
    forms.on_page_has_focus(move || {
        weak.upgrade()
            .and_then(|window| focused(window.window()))
            .is_some_and(|item| shown(&item))
    });
}
