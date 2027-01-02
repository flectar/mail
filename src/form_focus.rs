//! The keyboard focus of forms and the questions over them, where Slint can't
//! say it by itself (ui/form-focus.slint).

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::{FocusReason, KeyEvent};
use i_slint_core::item_tree::{ItemRc, ItemWeak, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, Clip, FocusScope, TextInput};
use i_slint_core::window::WindowInner;
use slint::platform::Key;
use slint::{ComponentHandle, Global, SharedString};
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::time::Duration;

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

/// Whether the control is still in the window. A button that was clicked
/// outlives the form or the message it closed until the click is over.
fn in_window(window: &slint::Window, item: &ItemRc) -> bool {
    let mut outermost = item.clone();
    while let Some(around) = outermost.parent_item(ParentItemTraversalMode::FindAllParents) {
        outermost = around;
    }
    WindowInner::from_pub(window)
        .try_component()
        .is_some_and(|window| outermost == ItemRc::new_root(window))
}

/// Whether the control is a button, also where a part of it has the focus.
fn is_button(item: &ItemRc) -> bool {
    let mut around = Some(item.clone());
    while let Some(item) = around {
        match item.accessible_role() {
            AccessibleRole::None => {
                around = item.parent_item(ParentItemTraversalMode::StopAtPopups);
            }
            role => return role == AccessibleRole::Button,
        }
    }
    false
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

/// What has the focus, unless it is hidden or gone from the window.
fn focused_in(window: &slint::Window) -> Option<ItemRc> {
    focused(window).filter(|item| shown(item) && in_window(window, item))
}

/// What a text field looked like as the window's layout changed.
struct Field {
    label: SharedString,
    text: SharedString,
    anchor: i32,
    cursor: i32,
    top: f32,
}

impl Field {
    fn read(item: &ItemRc) -> Option<Self> {
        let field = item.downcast::<TextInput>()?;
        let field = field.as_pin_ref();
        Some(Self {
            label: item.accessible_string_property(AccessibleStringProperty::Label)?,
            text: field.text(),
            anchor: field.anchor_position_byte_offset(),
            cursor: field.cursor_position_byte_offset(),
            top: top(item),
        })
    }

    /// The field that has taken this one's place, which has the same name and
    /// text. Of several it is the closest.
    fn successor(&self, window: &slint::Window) -> Option<ItemRc> {
        let component = WindowInner::from_pub(window).try_component()?;
        let mut closest: Option<(f32, ItemRc)> = None;
        ItemRc::new_root(component).visit_descendants(|item| {
            if let Some(field) = item.downcast::<TextInput>()
                && field.as_pin_ref().enabled()
                && field.as_pin_ref().text() == self.text
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_ref()
                    == Some(&self.label)
                && shown(item)
            {
                let way = (top(item) - self.top).abs();
                if closest.as_ref().is_none_or(|(closest, _)| way < *closest) {
                    closest = Some((way, item.clone()));
                }
            }
            ControlFlow::<()>::Continue(())
        });
        closest.map(|(_, item)| item)
    }
}

/// What had the focus as the window's layout changed.
struct Held {
    item: ItemWeak,
    field: Option<Field>,
    /// The form it is in.
    form: ItemWeak,
}

impl Held {
    /// Gives the focus to what is there instead, if the other layout has taken
    /// the control away: the same field, or else its form.
    fn hand_over(&self, window: &slint::Window) {
        let inner = WindowInner::from_pub(window);
        inner.ensure_tree_instantiated();
        if let Some(item) = focused(window)
            && (shown(&item) && in_window(window, &item)
                || Some(&item) != self.item.upgrade().as_ref())
        {
            return;
        }
        if let Some(field) = &self.field
            && let Some(item) = field.successor(window)
            && let Some(input) = item.downcast::<TextInput>()
        {
            inner.set_focus_item(&item, true, FocusReason::Programmatic);
            input.as_pin_ref().set_selection_offsets(
                &inner.window_adapter(),
                &item,
                field.anchor,
                field.cursor,
            );
        } else if let Some(form) = self
            .form
            .upgrade()
            .filter(|form| shown(form) && in_window(window, form))
        {
            inner.set_focus_item(&form, true, FocusReason::Programmatic);
        }
    }
}

fn top(item: &ItemRc) -> f32 {
    item.map_to_window(item.geometry().origin).y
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

    /// Whether one of them is still open.
    fn any(&self) -> bool {
        self.0
            .iter()
            .any(|form| form.upgrade().is_some_and(|item| shown(&item)))
    }

    /// The one that opened last of those still open.
    fn last(&self) -> Option<ItemRc> {
        let mut forms = self.0.iter().rev().filter_map(ItemWeak::upgrade);
        forms.find(shown)
    }

    /// The one that the control is in.
    fn around(&self, item: &ItemRc) -> Option<ItemRc> {
        let mut around = Some(item.clone());
        while let Some(item) = around {
            if self
                .0
                .iter()
                .any(|form| form.upgrade().as_ref() == Some(&item))
            {
                return Some(item);
            }
            around = item.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        None
    }

    /// Whether the control is in one of them.
    fn hold(&self, item: &ItemRc) -> bool {
        self.around(item).is_some()
    }

    /// Whether the focus is over the page, in one of them. A step of a form
    /// can take the control that had it away.
    fn covers(&self, focused: Option<&ItemRc>) -> bool {
        focused.map_or_else(|| self.any(), |item| self.hold(item))
    }
}

/// Whether a key is for the page: not a modifier alone, which screen readers
/// use, nor Back, and not one still held from pressing a control that went
/// away with it.
fn is_for_the_page(key: &KeyEvent) -> bool {
    let quiet = [
        Key::Shift,
        Key::ShiftR,
        Key::Control,
        Key::ControlR,
        Key::Alt,
        Key::AltGr,
        Key::Meta,
        Key::MetaR,
        Key::CapsLock,
        Key::Back,
    ];
    !key.repeat
        && !quiet
            .iter()
            .any(|quiet| key.text == SharedString::from(*quiet))
}

/// Gives the focus on as the control that had it is gone: to the form that is
/// open, or else to the closest part of the page around the control. False
/// where the page itself has to say who gets it. That part is any scope that
/// takes keys, so a button in a row that acts on Return, as a file's does, would
/// give them to the row.
fn pass_on(window: &slint::Window, opened: &Opened, around: &[ItemWeak]) -> bool {
    let closest = around.iter().filter_map(ItemWeak::upgrade).find(|item| {
        item.downcast::<FocusScope>()
            .is_some_and(|scope| scope.as_pin_ref().enabled())
            && shown(item)
            && in_window(window, item)
    });
    let Some(item) = closest
        .filter(|item| !opened.any() || opened.hold(item))
        .or_else(|| opened.last())
    else {
        return false;
    };
    WindowInner::from_pub(window).set_focus_item(&item, true, FocusReason::Programmatic);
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
    forms.on_step_on(move || {
        if let Some(window) = weak.upgrade() {
            WindowInner::from_pub(window.window()).focus_next_item();
        }
    });
    let weak = window.as_weak();
    forms.on_finish_word(move || {
        weak.upgrade()
            .is_some_and(|window| crate::input_method::finish_word(window.window()))
    });
    let opened = Rc::new(RefCell::new(Opened::default()));
    let weak = window.as_weak();
    forms.on_leave_keys({
        let opened = opened.clone();
        move || {
            let Some(window) = weak.upgrade() else {
                return false;
            };
            crate::input_method::finish_word(window.window());
            let forms = window.global::<crate::FormFocus>();
            if !forms.get_page_has_keys() || forms.get_composer_covers() || opened.borrow().any() {
                return false;
            }
            if let Some(item) = focused(window.window()).filter(is_button) {
                WindowInner::from_pub(window.window()).set_focus_item(
                    &item,
                    false,
                    FocusReason::Programmatic,
                );
                forms.set_keys_lost(forms.get_keys_lost().wrapping_add(1));
            }
            true
        }
    });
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
            // Over the page itself, no form is open whose opener still counts.
            if !opened.borrow().covers(item.as_ref()) {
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
    let before_composer = Rc::new(RefCell::new(Vec::<ItemWeak>::new()));
    let weak = window.as_weak();
    forms.on_composer_opens({
        let before_composer = before_composer.clone();
        let (left, opened, opener) = (left.clone(), opened.clone(), opener.clone());
        move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if window.global::<crate::FormFocus>().get_composer_covers() {
                return;
            }
            let item = focused(window.window());
            let mut before = before_composer.borrow_mut();
            before.clear();
            before.extend(item.as_ref().map(|item| item.downgrade()));
            // A form or a question can go away meanwhile, but what had the focus
            // before it stays.
            if opened.borrow().covers(item.as_ref()) {
                before.extend(left.borrow().iter().rev().cloned());
                before.push(opener.borrow().clone());
            }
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
            return_to(window.window(), &item);
        }
    });
    let weak = window.as_weak();
    forms.on_form_opened({
        let (opened, opener) = (opened.clone(), opener.clone());
        move || {
            let item = weak.upgrade().and_then(|window| focused(window.window()));
            if !opened.borrow().covers(item.as_ref()) {
                opener.replace(item.map(|item| item.downgrade()).unwrap_or_default());
            }
        }
    });
    let (forms_open, forms_held, forms_lost) = (opened.clone(), opened.clone(), opened.clone());
    let weak = window.as_weak();
    forms.on_page_returned(move |to_opener| {
        let opener = opener.take();
        let Some(window) = weak.upgrade() else {
            return false;
        };
        let phone = window.global::<crate::FormFocus>().get_on_screen_keyboard();
        let window = window.window();
        // A question over the page gave the focus back by itself, and one that
        // the system asks never took it. A form that goes away is still there
        // with its focus until the window is laid out again.
        if focused(window).is_some_and(|item| {
            shown(&item) && in_window(window, &item) && !opened.borrow().hold(&item)
        }) {
            return true;
        }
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
    forms.on_composer_closed(move |page_has_keys| {
        let before = before_composer.take();
        let Some(window) = weak.upgrade() else {
            return false;
        };
        let phone = window.global::<crate::FormFocus>().get_on_screen_keyboard();
        let window = window.window();
        if focused(window).is_some_and(|item| shown(&item) && in_window(window, &item)) {
            return true;
        }
        // A phone's keyboard doesn't come up for a field on the page.
        let before = before.iter().filter_map(ItemWeak::upgrade).find(shown);
        let Some(item) = before.filter(|item| {
            !(phone && item.downcast::<TextInput>().is_some())
                && !(page_has_keys && is_button(item) && !forms_open.borrow().hold(item))
        }) else {
            return false;
        };
        return_to(window, &item);
        true
    });
    let weak = window.as_weak();
    forms.on_page_has_focus(move || {
        weak.upgrade()
            .and_then(|window| focused_in(window.window()))
            .is_some()
    });
    let weak = window.as_weak();
    forms.on_field_has_focus(move || {
        weak.upgrade()
            .and_then(|window| focused_in(window.window()))
            .is_some_and(|item| item.downcast::<TextInput>().is_some())
    });
    let weak = window.as_weak();
    forms.on_menu_open(move || {
        weak.upgrade().is_some_and(|window| {
            !WindowInner::from_pub(window.window())
                .active_popups()
                .is_empty()
        })
    });
    // The next key asks, so nothing moves under a screen reader before that.
    let weak = window.as_weak();
    WindowInner::from_pub(window.window()).ask_when_focus_is_lost(Rc::new(move |key, around| {
        let Some(window) = weak.upgrade().filter(|_| is_for_the_page(key)) else {
            return;
        };
        if !WindowInner::from_pub(window.window())
            .active_popups()
            .is_empty()
        {
            return;
        }
        if !pass_on(window.window(), &forms_lost.borrow(), around) {
            let forms = window.global::<crate::FormFocus>();
            forms.set_keys_lost(forms.get_keys_lost().wrapping_add(1));
        }
    }));
    let weak = window.as_weak();
    let held = Rc::new(RefCell::new(None::<Held>));
    forms.on_layout_changes(move || {
        if held.borrow().is_some() {
            return;
        }
        let Some(item) = weak.upgrade().and_then(|window| focused(window.window())) else {
            return;
        };
        held.replace(Some(Held {
            item: item.downgrade(),
            field: Field::read(&item),
            form: forms_held
                .borrow()
                .around(&item)
                .map(|form| form.downgrade())
                .unwrap_or_default(),
        }));
        // The other layout is there once all that hangs on the size has changed.
        let (weak, held) = (weak.clone(), held.clone());
        slint::Timer::single_shot(Duration::ZERO, move || {
            let held = held.take();
            if let (Some(window), Some(held)) = (weak.upgrade(), held) {
                held.hand_over(window.window());
            }
        });
    });
}
