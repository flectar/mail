// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! The view that iOS's keyboards write to.
//!
//! winit's own view adopts `UIKeyInput` alone. For such a view iOS offers "only a small subset of
//! the available keyboards and languages", none that compose text, no corrections and no
//! dictation, and always the same keyboard:
//! <https://developer.apple.com/documentation/uikit/uikeyinput>
//!
//! This one adopts `UITextInput`. It lies over winit's view, draws nothing and leaves all touches
//! to that. It is the first responder while a text input has the focus, tells UIKit what the text
//! input shows and hands on what UIKit does to the text.

mod edit_menu;
mod handles;
mod touches;

use std::cell::{Cell, OnceCell, RefCell};
use std::ops::Range;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use i_slint_common::unicode_utils::{
    byte_offset_to_utf16_offset, utf16_offset_to_byte_offset_clamped,
};
use i_slint_core::animations::Instant as SlintInstant;
use i_slint_core::input::{InternalKeyEvent, KeyEvent, KeyEventType, key_codes};
use i_slint_core::item_tree::{ItemRc, ItemWeak, ParentItemTraversalMode};
use i_slint_core::items::{
    CapitalizationMode, FocusReason, InputMethodHints, InputType, TextCursorAffinity, TextInput,
};
use i_slint_core::lengths::{LogicalPoint, LogicalRect};
use i_slint_core::timers::{Timer, TimerMode};
use i_slint_core::window::{InputMethodRequest, WindowAdapter, WindowInner};
use objc2::rc::{Retained, Weak as WeakId};
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send, sel,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSComparisonResult, NSDictionary,
    NSInteger, NSNotification, NSNotificationCenter, NSNumber, NSPoint, NSRange, NSRect, NSSize,
    NSString,
};
use objc2_ui_kit::{
    NSWritingDirection, UIEditMenuConfiguration, UIEditMenuInteraction,
    UIEditMenuInteractionAnimating, UIEditMenuInteractionDelegate, UIEvent, UIKeyInput,
    UIKeyboardIsLocalUserInfoKey, UIKeyboardType, UIKeyboardWillHideNotification, UIMenu,
    UIMenuElement, UIResponder, UIReturnKeyType, UITextAutocapitalizationType,
    UITextAutocorrectionType, UITextDirection, UITextGranularity, UITextInlinePredictionType,
    UITextInput, UITextInputDelegate, UITextInputStringTokenizer, UITextInputTokenizer,
    UITextInputTraits, UITextLayoutDirection, UITextLoupeSession, UITextPosition, UITextRange,
    UITextSelectionDisplayInteraction, UITextSelectionDisplayInteractionDelegate,
    UITextSelectionRect, UITextSmartDashesType, UITextSmartInsertDeleteType, UITextSmartQuotesType,
    UITextSpellCheckingType, UITextStorageDirection, UIView, UIViewAutoresizing,
};

use winit::event::TouchPhase;

use crate::winitwindowadapter::WinitWindowAdapter;
use handles::{Ends, Grip};
use touches::{
    AT_CURSOR, HOLD, Menu, MenuOf, Near, Selected, Step, Touches, drags_to, reaches_composition,
    reaches_cursor,
};

/// How long the bubble at a word that iOS corrects has to have faded. That took up to 350 ms on iOS
/// 18.6, 26.5 and 27.2.
const BUBBLE_FADES: Duration = Duration::from_millis(500);

/// The thin spaces that iOS's Chinese keyboards show between the syllables of what is composed, the
/// first one for Zhuyin and the other one for Pinyin.
const BETWEEN_SYLLABLES: [char; 2] = ['\u{2004}', '\u{2006}'];

#[derive(Default)]
pub(crate) struct InputMethod {
    /// The view for the text input that has the focus.
    view: RefCell<Option<Retained<TextInputView>>>,
    /// Those before it, until the keyboard has gone from them.
    last: RefCell<Vec<Retained<TextInputView>>>,
    /// Whether a finger lifts, and what that does to the text isn't done yet.
    finger_lifts: Cell<bool>,
    /// Whether the keyboard has to come then.
    keyboard_is_due: Cell<bool>,
    touches: Rc<RefCell<Touches<ItemWeak>>>,
    /// The finger that has the cursor or a handle of the selection.
    grip: RefCell<Option<Grip>>,
    /// Until the finger that is down near the cursor has that.
    pick_up_due: Timer,
    /// Until the finger that is down is held.
    hold_due: Timer,
}

impl InputMethod {
    fn view(&self) -> Option<Retained<TextInputView>> {
        self.view.borrow().clone()
    }

    pub(crate) fn request(
        &self,
        window_adapter: &Weak<WinitWindowAdapter>,
        winit_window: &winit::window::Window,
        request: &InputMethodRequest,
    ) {
        match request {
            InputMethodRequest::Enable(_) => {
                let Some(adapter) = window_adapter.upgrade() else { return };
                let client = WindowInner::from_pub(adapter.window()).focus_item.borrow().clone();
                let current = self.view().filter(|view| view.ivars().client == client);
                let has_come = current.is_none();
                let view = current.unwrap_or_else(|| {
                    // UIKit keeps what it knows of a text by its view, so each input has its own.
                    let view = TextInputView::new(
                        window_adapter.clone(),
                        client,
                        self.touches.clone(),
                        &super::content_view(winit_window),
                    );
                    self.last.borrow_mut().extend(self.view.replace(Some(view.clone())));
                    view
                });
                view.read_text_input();
                if has_come {
                    let is_empty = view.document().len() == 0;
                    let client = view.ivars().client.clone();
                    self.touches.borrow_mut().comes_to_text(client, is_empty);
                }
                match self.finger_lifts.get() {
                    true => self.keyboard_is_due.set(true),
                    false => self.bring_keyboard(),
                }
            }
            InputMethodRequest::Update(_) => {
                if let Some(view) = self.view() {
                    view.read_text_input();
                }
            }
            InputMethodRequest::Disable => {
                self.keyboard_is_due.set(false);
                let Some(view) = self.view.take() else { return };
                view.leave();
                self.last.borrow_mut().push(view);
                // An application that has a word finished, as before it saves, gives the text input
                // the focus back right away. The keyboard would go and come again.
                let Some(adapter) = window_adapter.upgrade() else { return };
                let window_adapter = window_adapter.clone();
                let context = WindowInner::from_pub(adapter.window()).context();
                context.single_shot(Default::default(), move || {
                    if let Some(adapter) = window_adapter.upgrade() {
                        adapter.input_method.put_keyboard_away();
                    }
                });
            }
            _ => {}
        }
    }

    /// Brings the keyboard to the text input that has the focus.
    fn bring_keyboard(&self) {
        if let Some(view) = self.view() {
            view.becomeFirstResponder();
        }
        // Only now, as the keyboard stays when one view takes over from another.
        for last in self.last.take() {
            last.leave();
            last.removeFromSuperview();
        }
    }

    /// Puts the keyboard away, unless a text input has the focus again.
    fn put_keyboard_away(&self) {
        if self.view.borrow().is_none() {
            for last in self.last.take() {
                last.leave();
                last.resignFirstResponder();
                last.removeFromSuperview();
            }
        }
    }

    /// Takes a finger of the window, and hands it on to that unless it has the cursor or a handle of
    /// the selection. It did this at `now`, and a busy application gets to that later.
    pub(crate) fn touch(
        &self,
        window_adapter: &Weak<WinitWindowAdapter>,
        id: i32,
        position: LogicalPoint,
        phase: TouchPhase,
        now: Instant,
    ) {
        match phase {
            TouchPhase::Started => {
                // Two fingers do something else.
                self.grip.borrow_mut().take_if(|grip| grip.in_window);
                if self.grip.borrow().is_none()
                    && !taps_again(window_adapter, position, now)
                    && let Some(view) = self.view()
                    && let Some(grip) = view.grip(id, (position, now))
                {
                    view.take_menu_back();
                    self.grip.replace(Some(grip));
                    return;
                }
            }
            // The timers can be late.
            TouchPhase::Moved => {
                self.rest(window_adapter, now);
                self.grip_held(id, now);
            }
            TouchPhase::Ended => self.rest(window_adapter, now),
            TouchPhase::Cancelled => {}
        }
        let grip = self.grip.borrow_mut().take_if(|grip| grip.finger == id);
        let Some(mut grip) = grip else {
            return self.touch_text(window_adapter, id, position, phase, now);
        };
        // The focus can be in another text by now, or nowhere.
        let view = self.view().filter(|view| view.ivars().client == grip.client);
        if phase != TouchPhase::Cancelled && grip.goes_to(position) {
            self.take_from_window(window_adapter, &mut grip);
            if let Some(view) = &view {
                view.drag(&mut grip, position);
            }
        }
        match phase {
            TouchPhase::Started | TouchPhase::Moved => {
                self.grip.replace(Some(grip));
            }
            // A tap is one on the text, or on what else is under the handle.
            TouchPhase::Ended if !grip.drags && now - grip.landed.1 < HOLD => {
                let (at, landed) = grip.landed;
                if !grip.in_window {
                    self.touch_text(window_adapter, id, at, TouchPhase::Started, landed);
                }
                self.touch_text(window_adapter, id, position, TouchPhase::Ended, now);
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.take_from_window(window_adapter, &mut grip);
                let Some(view) = view else { return };
                view.hide_loupe();
                view.end_drag();
                if let Some(after) = view.menu_after(&grip)
                    && (grip.drags || phase == TouchPhase::Ended)
                {
                    view.show_menu_in(after);
                }
            }
        }
    }

    /// The cursor has come to a finger that is held, and goes along with that from there.
    fn grip_held(&self, id: i32, now: Instant) {
        let touches = self.touches.borrow();
        let Some(held) = touches.held().filter(|finger| finger.id == id) else { return };
        let (at, before) = (LogicalPoint::new(held.at.0, held.at.1), held.before.clone());
        drop(touches);
        if self.grip.borrow().is_none()
            && let Some(view) = self.view().filter(|view| view.document().selection().is_empty())
        {
            // The keyboard may have been put away.
            view.becomeFirstResponder();
            let from = before.filter(|before| before.input == view.ivars().client);
            let from = from.filter(|from| from.range.is_empty()).map(|from| from.range.start);
            let mut grip = view.grip_cursor(id, (at, now), from);
            // It can't be a tap any more.
            grip.drags = true;
            self.grip.replace(Some(grip));
        }
    }

    /// The finger that has the cursor doesn't tap the text any more.
    fn take_from_window(&self, window_adapter: &Weak<WinitWindowAdapter>, grip: &mut Grip) {
        if std::mem::take(&mut grip.in_window) {
            self.touches.borrow_mut().is_cancelled(grip.finger);
            let (at, now) = (grip.landed.0, Instant::now());
            self.hand_on(window_adapter, grip.finger, at, TouchPhase::Cancelled, now);
        }
    }

    /// Has the window take a finger, which did that at a time.
    fn hand_on(
        &self,
        window_adapter: &Weak<WinitWindowAdapter>,
        id: i32,
        position: LogicalPoint,
        phase: TouchPhase,
        time: Instant,
    ) {
        let Some(adapter) = window_adapter.upgrade() else { return };
        let time = on_slints_clock(WindowInner::from_pub(adapter.window()), time);
        adapter.hand_on_touch(id, position, phase, Some(time));
    }

    /// Hands a finger on to the window, and does what it means to the menu and the loupe.
    fn touch_text(
        &self,
        window_adapter: &Weak<WinitWindowAdapter>,
        id: i32,
        position: LogicalPoint,
        phase: TouchPhase,
        now: Instant,
    ) {
        let at = (position.x, position.y);
        if phase == TouchPhase::Started {
            let view = self.view();
            let before = view.as_ref().and_then(|view| view.selected());
            let near = view.as_ref().filter(|_| self.grip.borrow().is_none());
            let near = near.and_then(|view| view.near(position));
            let lacks_keyboard = view.as_ref().is_some_and(|view| !view.isFirstResponder());
            let menu_was_due = view.is_some_and(|view| {
                view.hide_loupe();
                view.take_menu_back()
            });
            let again = taps_again(window_adapter, position, now);
            self.touches.borrow_mut().lands(id, (at, now), again, before, menu_was_due, near);
            if lacks_keyboard {
                self.touches.borrow_mut().brings_keyboard();
            }
            // Before the text has the finger: one that the application draws itself has a timer of
            // its own for this, and UIKit has to hear of it first.
            self.rest_until(&self.hold_due, window_adapter, now + HOLD);
        }
        let mut goes_on = Menu::Leave;
        if phase == TouchPhase::Moved {
            goes_on = self.touches.borrow_mut().moves(id, at);
            // From near what is being composed it takes the cursor along then, and nothing around
            // the text scrolls.
            self.rest(window_adapter, now);
            if self.grip.borrow().as_ref().is_some_and(|grip| grip.finger == id) {
                return;
            }
        }
        let hand_on = || {
            if phase == TouchPhase::Ended && self.touches.borrow().taps(id, now) {
                self.begin();
            }
            let cursor = self.view().filter(|_| phase == TouchPhase::Ended).map(|view| {
                let client = view.ivars().client.clone();
                (client, view.document().cursor, view.cursor_rect())
            });
            // The finger may move the focus to another text input. The keyboard takes a word that it
            // finds the cursor in for one that is typed just now, and ends it with a space there as
            // the cursor goes on. So it comes once the cursor is where it stays.
            self.finger_lifts.set(phase == TouchPhase::Ended);
            self.hand_on(window_adapter, id, position, phase, now);
            if phase == TouchPhase::Ended
                && self.touches.borrow().taps_text(id, now)
                && let Some(view) = self.view()
            {
                let stays = self.touches.borrow().taps_cursor(id, now);
                let is_near = self.touches.borrow().is_near_composition(id);
                match cursor.filter(|(client, ..)| stays && *client == view.ivars().client) {
                    _ if view.is_composing() && is_near => view.go_within_composition(position),
                    _ if view.is_composing() => view.finish_composition(),
                    Some((_, offset, line)) => view.go_back(offset, line),
                    None => view.go_beside_word(),
                }
            }
            self.finger_lifts.set(false);
            if self.keyboard_is_due.take() {
                self.bring_keyboard();
            }
        };
        let may_change = {
            let touches = self.touches.borrow();
            match phase {
                TouchPhase::Started => touches.taps_twice(id),
                TouchPhase::Moved | TouchPhase::Cancelled => false,
                TouchPhase::Ended => touches.taps(id, now),
            }
        };
        if phase == TouchPhase::Moved
            && self.touches.borrow().selects_along(id)
            && let Some(view) = self.view().filter(|view| !view.is_composing())
        {
            view.begin_drag();
        }
        match may_change {
            true => self.change(hand_on),
            false => hand_on(),
        }

        let view = self.view();
        let menu = match phase {
            TouchPhase::Started => return,
            TouchPhase::Moved => goes_on,
            TouchPhase::Ended => {
                let after = view.as_ref().and_then(|view| view.selected());
                self.touches.borrow_mut().lifts(id, now, after)
            }
            TouchPhase::Cancelled => {
                self.touches.borrow_mut().is_cancelled(id);
                Menu::Leave
            }
        };
        let Some(view) = view else { return };
        if phase != TouchPhase::Moved {
            view.hide_loupe();
            view.end_drag();
        }
        match menu {
            Menu::Leave => {}
            Menu::Hide => {
                view.hide_menu();
            }
            Menu::Show { after } => view.show_menu_in(after),
        }
    }

    /// Has a finger do what may change the selection, or read the text as a button does. What is
    /// being composed is told of only where the finger does something to that.
    fn change(&self, change: impl FnOnce()) {
        match self.view().filter(|view| !view.is_composing()) {
            Some(view) => view.change(false, change),
            None => change(),
        }
    }

    /// The finger that is down now does something with the text.
    fn begin(&self) {
        let selected = self.view().and_then(|view| view.selected());
        self.touches.borrow_mut().begins_with(selected);
    }

    /// Comes back to the finger that is down with [`Self::rest`].
    fn rest_until(&self, timer: &Timer, window_adapter: &Weak<WinitWindowAdapter>, then: Instant) {
        let window_adapter = window_adapter.clone();
        let wait = then.saturating_duration_since(Instant::now());
        timer.start(TimerMode::SingleShot, wait, move || {
            if let Some(adapter) = window_adapter.upgrade() {
                // Slint counts in whole milliseconds.
                adapter.input_method.rest(&window_adapter, Instant::now().max(then));
            }
        });
    }

    /// A finger near the cursor soon has that, and so does one near what is being composed. One that
    /// is held elsewhere on the text moves the cursor and brings the loupe.
    fn rest(&self, window_adapter: &Weak<WinitWindowAdapter>, now: Instant) {
        let picks_up = self.touches.borrow_mut().picks_up_cursor(now).cloned();
        if let Some(finger) = picks_up
            && let Some(view) = self.view()
        {
            let place = |(x, y)| LogicalPoint::new(x, y);
            let landed = (place(finger.start), finger.landed);
            let grip = match finger.near {
                Some(Near::Composition) => {
                    let mut grip = view.grip_composition(finger.id, landed);
                    self.take_from_window(window_adapter, &mut grip);
                    view.drag(&mut grip, place(finger.at));
                    grip
                }
                _ => view.grip_cursor(finger.id, landed, Some(view.document().cursor)),
            };
            self.grip.replace(Some(grip));
        }
        let held =
            self.grip.borrow_mut().take_if(|grip| grip.in_window && now - grip.landed.1 >= HOLD);
        if let Some(mut grip) = held {
            self.take_from_window(window_adapter, &mut grip);
            self.grip.replace(Some(grip));
        }
        if !self.touches.borrow_mut().begins_to_hold(now) {
            return;
        }
        self.change(|| {
            self.begin();
            if let Some(adapter) = window_adapter.upgrade() {
                WindowInner::from_pub(adapter.window()).finger_is_held();
            }
        });
        if let Some(view) = self.view() {
            view.follow_finger();
        }
    }

    /// The finger that is down has pressed a text, which may only get the focus as it lifts.
    pub(crate) fn text_pressed(&self, window_adapter: &Weak<WinitWindowAdapter>) {
        self.touches.borrow_mut().presses_text();
        // Something that scrolls may have held the press back for longer than that.
        let picks_up_at = self.touches.borrow().picks_up_at();
        if let Some(then) = picks_up_at {
            self.rest_until(&self.pick_up_due, window_adapter, then);
        }
    }

    /// The application does something of its own for the tap that is about to end.
    pub(crate) fn tap_is_answered(&self) {
        self.touches.borrow_mut().tap_is_answered();
    }

    /// The focus is about to leave the text input. Once it has, what the keyboard still holds back
    /// for the last word would come too late.
    pub(crate) fn text_is_left(&self) {
        let Some(view) = self.view() else { return };
        if view.isFirstResponder() || view.is_composing() {
            view.end_drag();
            // The application may have changed the text just now.
            view.read_text_input();
            match view.is_composing() {
                true => view.finish_composition(),
                false => view.change(false, || {}),
            }
        }
        if let Some(selected) = view.selected() {
            let is_gone = |input: &ItemWeak| input.upgrade().is_none();
            self.touches.borrow_mut().leaves_text(selected, is_gone);
        }
    }

    /// After each frame, as the text may have moved in it.
    pub(crate) fn follow_text(&self) {
        if let Some(view) = self.view() {
            view.follow_selection();
            view.follow_menu();
        }
    }
}

/// Whether a finger that came down there goes on with the tap before. That is as Slint counts it,
/// which selects a word then.
fn taps_again(
    window_adapter: &Weak<WinitWindowAdapter>,
    position: LogicalPoint,
    time: Instant,
) -> bool {
    window_adapter.upgrade().is_some_and(|adapter| {
        let window = WindowInner::from_pub(adapter.window());
        window.taps_again(position, on_slints_clock(window, time))
    })
}

fn on_slints_clock(window: &WindowInner, time: Instant) -> SlintInstant {
    SlintInstant::now(window.context()) - time.elapsed()
}

/// What a text input shows. The text being composed, which UIKit calls marked, is in it. All
/// places are in UTF-16, as UIKit counts.
struct Document {
    text: String,
    string: Retained<NSString>,
    cursor: usize,
    anchor: usize,
    marked: Option<Range<usize>>,
}

impl PartialEq for Document {
    fn eq(&self, other: &Self) -> bool {
        self.has_text_of(other) && self.selection() == other.selection()
    }
}

impl Document {
    /// From a text and places in it as Slint has them. `composing` is the text being composed at
    /// the cursor, and what is selected in that.
    fn new(text: &str, cursor: usize, anchor: usize, composing: (&str, Range<usize>)) -> Self {
        let (marked, selected) = composing;
        let text = [&text[..cursor], marked, &text[cursor..]].concat();
        let (marked, anchor, cursor) = if marked.is_empty() {
            (None, anchor, cursor)
        } else {
            let marked = cursor..cursor + marked.len();
            (Some(marked), cursor + selected.start, cursor + selected.end)
        };
        let [cursor, anchor] = [cursor, anchor].map(|at| byte_offset_to_utf16_offset(&text, at));
        let marked = marked.map(|marked| {
            byte_offset_to_utf16_offset(&text, marked.start)
                ..byte_offset_to_utf16_offset(&text, marked.end)
        });
        Self { string: NSString::from_str(&text), text, cursor, anchor, marked }
    }

    fn len(&self) -> usize {
        self.string.length()
    }

    fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    /// What is being composed, as it goes into the text.
    fn composed(&self) -> Option<String> {
        self.marked.as_ref().map(|marked| self.part(marked).replace(BETWEEN_SYLLABLES, ""))
    }

    /// Where a place is once the composition has ended.
    fn after_composition(&self, offset: usize) -> usize {
        let Some(marked) = &self.marked else { return offset };
        let before = marked.start..offset.clamp(marked.start, marked.end);
        offset - self.part(&before).matches(BETWEEN_SYLLABLES).count()
    }

    fn has_text_of(&self, other: &Self) -> bool {
        self.text == other.text && self.marked == other.marked
    }

    fn byte_offset(&self, offset: usize) -> usize {
        utf16_offset_to_byte_offset_clamped(&self.text, offset)
    }

    fn part(&self, range: &Range<usize>) -> &str {
        &self.text[self.byte_offset(range.start)..self.byte_offset(range.end)]
    }

    fn text_before(&self, offset: usize) -> &str {
        self.part(&(0..offset))
    }

    /// Like [`Self::part`] for UIKit, which asks so often that this doesn't count from the start.
    fn string_in(&self, range: &Range<usize>) -> Retained<NSString> {
        let [start, end] = [range.start, range.end].map(|at| at.min(self.len()));
        self.string.substringWithRange(NSRange::new(start, end - start))
    }

    /// This one with something else in a range, and the cursor after that.
    fn with(&self, range: &Range<usize>, text: &str) -> Self {
        let (start, end) = (self.byte_offset(range.start), self.byte_offset(range.end));
        let cursor = start + text.len();
        let text = [&self.text[..start], text, &self.text[end..]].concat();
        Self::new(&text, cursor, cursor, ("", 0..0))
    }

    /// The nearest place in a direction that isn't inside of a letter, such as an emoji.
    fn between_letters(&self, offset: usize, forward: bool) -> usize {
        if offset >= self.len() {
            return self.len();
        }
        let letter = self.string.rangeOfComposedCharacterSequenceAtIndex(offset);
        if forward && letter.location != offset {
            letter.location + letter.length
        } else {
            letter.location
        }
    }

    /// The place so many letters further on, or the end of the text before that.
    fn letters_from(&self, offset: usize, count: NSInteger) -> usize {
        let mut offset = offset.min(self.len());
        for _ in 0..count.unsigned_abs() {
            offset = match count > 0 {
                true if offset < self.len() => self.between_letters(offset + 1, true),
                false if offset > 0 => self.between_letters(offset - 1, false),
                _ => break,
            };
        }
        offset
    }
}

fn middle(line: NSRect) -> f64 {
    line.origin.y + line.size.height / 2.
}

/// Whether two places are in the same line, going by the cursor there. It can be higher at one.
fn is_same_line(one: NSRect, other: NSRect) -> bool {
    let has_middle_of = |line: NSRect, other: NSRect| {
        (line.origin.y..line.origin.y + line.size.height).contains(&middle(other))
    };
    has_middle_of(one, other) || has_middle_of(other, one)
}

/// The text of a string. Half a surrogate pair, which UTF-8 doesn't have, is replaced.
fn text_of(string: &NSString) -> String {
    let units: Vec<u16> = (0..string.length()).map(|at| string.characterAtIndex(at)).collect();
    String::from_utf16_lossy(&units)
}

define_class!(
    #[unsafe(super = UITextPosition)]
    #[thread_kind = MainThreadOnly]
    #[name = "SlintTextPosition"]
    #[ivars = usize]
    struct TextPosition;
);

impl TextPosition {
    fn at(offset: usize, mtm: MainThreadMarker) -> Retained<UITextPosition> {
        let this = Self::alloc(mtm).set_ivars(offset);
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.into_super()
    }
}

/// The offset of a place in the text. UIKit has been seen to hand out plain ones of its own, as
/// when a Japanese keyboard comes up.
fn offset_of(position: &UITextPosition) -> Option<usize> {
    position.downcast_ref::<TextPosition>().map(|position| *position.ivars())
}

define_class!(
    #[unsafe(super = UITextRange)]
    #[thread_kind = MainThreadOnly]
    #[name = "SlintTextRange"]
    #[ivars = Range<usize>]
    struct TextRange;

    impl TextRange {
        #[unsafe(method_id(start))]
        fn start(&self) -> Retained<UITextPosition> {
            TextPosition::at(self.ivars().start, self.mtm())
        }

        #[unsafe(method_id(end))]
        fn end(&self) -> Retained<UITextPosition> {
            TextPosition::at(self.ivars().end, self.mtm())
        }

        #[unsafe(method(isEmpty))]
        fn is_empty(&self) -> bool {
            self.ivars().is_empty()
        }
    }
);

impl TextRange {
    /// The range between two places, whichever comes first.
    fn between(one: usize, other: usize, mtm: MainThreadMarker) -> Retained<UITextRange> {
        let this = Self::alloc(mtm).set_ivars(one.min(other)..one.max(other));
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.into_super()
    }
}

fn offsets_of(range: &UITextRange) -> Option<Range<usize>> {
    range.downcast_ref::<TextRange>().map(|range| range.ivars().clone())
}

define_class!(
    /// UIKit's own finds words, sentences and paragraphs. Lines, left and right depend on how the
    /// text is laid out, which a subclass has to answer for:
    /// <https://developer.apple.com/documentation/uikit/uitextinputstringtokenizer>
    #[unsafe(super = UITextInputStringTokenizer)]
    #[thread_kind = MainThreadOnly]
    #[name = "SlintTextInputTokenizer"]
    #[ivars = WeakId<TextInputView>]
    struct Tokenizer;

    unsafe impl NSObjectProtocol for Tokenizer {}

    unsafe impl UITextInputTokenizer for Tokenizer {
        #[unsafe(method(isPosition:atBoundary:inDirection:))]
        fn is_at_boundary(
            &self,
            position: &UITextPosition,
            granularity: UITextGranularity,
            direction: UITextDirection,
        ) -> bool {
            let direction = self.along_the_text(position, granularity, direction);
            // Forward, that is the end of the line which the letter before is on.
            match self.line(position, granularity, !is_forward(direction)) {
                Some((at, line)) => at == if is_forward(direction) { line.end } else { line.start },
                None => unsafe {
                    msg_send![super(self), isPosition: position, atBoundary: granularity, inDirection: direction]
                },
            }
        }

        #[unsafe(method(isPosition:withinTextUnit:inDirection:))]
        fn is_within(
            &self,
            position: &UITextPosition,
            granularity: UITextGranularity,
            direction: UITextDirection,
        ) -> bool {
            let direction = self.along_the_text(position, granularity, direction);
            match self.line(position, granularity, is_forward(direction)) {
                Some((at, line)) => goes_on(at, &line, direction),
                None => unsafe {
                    msg_send![super(self), isPosition: position, withinTextUnit: granularity, inDirection: direction]
                },
            }
        }

        #[unsafe(method_id(positionFromPosition:toBoundary:inDirection:))]
        fn to_boundary(
            &self,
            position: &UITextPosition,
            granularity: UITextGranularity,
            direction: UITextDirection,
        ) -> Option<Retained<UITextPosition>> {
            let direction = self.along_the_text(position, granularity, direction);
            // At the end of a line that is this place again, as in UIKit's own text views. Command
            // and an arrow key stay in the line by it.
            match self.line(position, granularity, is_forward(direction)) {
                Some((_, line)) => {
                    let to = if is_forward(direction) { line.end } else { line.start };
                    Some(TextPosition::at(to, self.mtm()))
                }
                None => unsafe {
                    msg_send![super(self), positionFromPosition: position, toBoundary: granularity, inDirection: direction]
                },
            }
        }

        #[unsafe(method_id(rangeEnclosingPosition:withGranularity:inDirection:))]
        fn range_enclosing(
            &self,
            position: &UITextPosition,
            granularity: UITextGranularity,
            direction: UITextDirection,
        ) -> Option<Retained<UITextRange>> {
            let direction = self.along_the_text(position, granularity, direction);
            match self.line(position, granularity, is_forward(direction)) {
                Some((at, line)) => goes_on(at, &line, direction)
                    .then(|| TextRange::between(line.start, line.end, self.mtm())),
                None => unsafe {
                    msg_send![super(self), rangeEnclosingPosition: position, withGranularity: granularity, inDirection: direction]
                },
            }
        }
    }
);

fn is_forward(direction: UITextDirection) -> bool {
    direction == UITextStorageDirection::Forward.0
}

/// Whether a line goes on in a direction. At its end it doesn't, so UIKit finds no line there: it
/// underlines a corrected word line by line until there is none, which froze iOS 18.
/// <https://developer.apple.com/documentation/uikit/uitextinputtokenizer/rangeenclosingposition(_:with:indirection:)>
fn goes_on(at: usize, line: &Range<usize>, direction: UITextDirection) -> bool {
    if is_forward(direction) { at < line.end } else { at > line.start }
}

impl Tokenizer {
    fn new(view: &TextInputView) -> Retained<Self> {
        let this = Self::alloc(view.mtm()).set_ivars(WeakId::new(view));
        let view: &UIResponder = view;
        unsafe { msg_send![super(this), initWithTextInput: view] }
    }

    /// Whether left, right, up or down is forward or backward in the text. For a line that
    /// depends on where it starts, not on the letter at the place.
    fn along_the_text(
        &self,
        position: &UITextPosition,
        granularity: UITextGranularity,
        direction: UITextDirection,
    ) -> UITextDirection {
        let rtl = || {
            let view = self.ivars().load();
            view.zip(offset_of(position)).is_some_and(|(view, at)| {
                match granularity == UITextGranularity::Line {
                    true => view.starts_at_the_right(at),
                    false => view.is_rtl_at(at),
                }
            })
        };
        let forward = match UITextLayoutDirection(direction) {
            UITextLayoutDirection::Left => rtl(),
            UITextLayoutDirection::Right => !rtl(),
            UITextLayoutDirection::Up => false,
            UITextLayoutDirection::Down => true,
            _ => return direction,
        };
        match forward {
            true => UITextStorageDirection::Forward.0,
            false => UITextStorageDirection::Backward.0,
        }
    }

    /// The offset of a place and the line with the letter after or before it, if UIKit asks for
    /// lines.
    fn line(
        &self,
        position: &UITextPosition,
        granularity: UITextGranularity,
        after: bool,
    ) -> Option<(usize, Range<usize>)> {
        if granularity != UITextGranularity::Line {
            return None;
        }
        let at = offset_of(position)?;
        let beside = if after {
            TextCursorAffinity::NextCharacter
        } else {
            TextCursorAffinity::PreviousCharacter
        };
        Some((at, self.ivars().load()?.line_at(at, beside)?))
    }
}

/// A change that UIKit hasn't heard of.
struct Untold {
    /// What it takes the text for.
    known: Rc<Document>,
    of_text: bool,
}

struct TextInputViewIvars {
    window_adapter: Weak<WinitWindowAdapter>,
    client: ItemWeak,
    touches: Rc<RefCell<Touches<ItemWeak>>>,
    document: RefCell<Rc<Document>>,
    /// What is selected in the text being composed, in bytes. Slint keeps that to itself.
    selected_in_marked: Cell<(usize, usize)>,
    input_type: Cell<InputType>,
    hints: RefCell<InputMethodHints>,
    input_delegate: RefCell<WeakId<ProtocolObject<dyn UITextInputDelegate>>>,
    tokenizer: OnceCell<Retained<Tokenizer>>,
    /// While UIKit changes the text itself, or has been told that it changes.
    edits: Cell<bool>,
    /// While a finger drags the cursor or an end of the selection, once UIKit has been told so.
    drags: Cell<bool>,
    /// A change that UIKit is still to be told of.
    untold: RefCell<Option<Untold>>,
    /// While UIKit hears of a change that is made already, and still sees the text before that.
    is_past: Cell<bool>,
    /// Whether the text input has another view now, or will get one with the focus.
    is_left: Cell<bool>,
    /// Whether iOS told that this application's keyboard goes since the view began to give it up.
    keyboard_goes: Cell<bool>,
    /// Runs until the bubble at a word that the keyboard has corrected has faded.
    bubble_fades: Timer,
    menu: OnceCell<Retained<UIEditMenuInteraction>>,
    menu_of_text: RefCell<MenuOf<(NSRect, f32)>>,
    /// Runs until the menu is shown, or it is time to look again whether the text rests.
    menu_due: Timer,
    handles: OnceCell<Retained<UITextSelectionDisplayInteraction>>,
    /// Where the handles are.
    ends: Cell<Option<Ends>>,
    loupe: RefCell<Option<Retained<UITextLoupeSession>>>,
}

define_class!(
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[name = "SlintTextInputView"]
    #[ivars = TextInputViewIvars]
    struct TextInputView;

    impl TextInputView {
        #[unsafe(method(canBecomeFirstResponder))]
        fn can_become_first_responder(&self) -> bool {
            self.with_text_input(|_, _, _| ()).is_some()
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let becomes: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            self.turn_handles();
            becomes
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.ivars().keyboard_goes.set(false);
            let resigns: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if resigns {
                // As in UIKit's own fields, also where another application takes the keyboard.
                self.take_menu_away();
                self.turn_handles();
            }
            if resigns && self.ivars().keyboard_goes.get() && !self.ivars().is_left.get() {
                self.keyboard_went();
            }
            resigns
        }

        #[unsafe(method(tintColorDidChange))]
        fn tint_color_did_change(&self) {
            let _: () = unsafe { msg_send![super(self), tintColorDidChange] };
            self.refresh_handles();
        }

        #[unsafe(method(slintKeyboardWillHide:))]
        fn keyboard_will_hide(&self, notification: &NSNotification) {
            let is_local = notification
                .userInfo()
                .and_then(|told| told.objectForKey(unsafe { UIKeyboardIsLocalUserInfoKey }))
                .and_then(|is_local| is_local.downcast::<NSNumber>().ok());
            self.ivars().keyboard_goes.set(is_local.is_none_or(|is_local| is_local.as_bool()));
        }

        /// Passes over winit's view, which has a keyboard of its own. It would get what this one
        /// gives back, and the keyboard would stay while no text input has the focus.
        #[unsafe(method_id(nextResponder))]
        fn next_responder(&self) -> Option<Retained<UIResponder>> {
            self.superview().and_then(|content_view| content_view.nextResponder())
        }

        /// A view that is turned off as a whole wouldn't get what is typed either.
        #[unsafe(method(pointInside:withEvent:))]
        fn point_inside(&self, _point: NSPoint, _event: Option<&UIEvent>) -> bool {
            false
        }

        /// Screen readers have the text input from AccessKit, and would find it twice.
        #[unsafe(method(accessibilityElementsHidden))]
        fn accessibility_elements_hidden(&self) -> bool {
            true
        }

        #[unsafe(method(canPerformAction:withSender:))]
        fn can_perform_action(&self, action: Sel, sender: Option<&AnyObject>) -> bool {
            self.can_perform(action).unwrap_or_else(|| unsafe {
                msg_send![super(self), canPerformAction: action, withSender: sender]
            })
        }

        #[unsafe(method(cut:))]
        fn cut(&self, _sender: Option<&AnyObject>) {
            self.press_with_control("x", false);
        }

        #[unsafe(method(copy:))]
        fn copy(&self, _sender: Option<&AnyObject>) {
            self.press_with_control("c", false);
        }

        #[unsafe(method(paste:))]
        fn paste(&self, _sender: Option<&AnyObject>) {
            self.press_with_control("v", false);
        }

        #[unsafe(method(pasteAndMatchStyle:))]
        fn paste_and_match_style(&self, _sender: Option<&AnyObject>) {
            self.press_with_control("v", true);
        }

        #[unsafe(method(select:))]
        fn select_at_cursor(&self, _sender: Option<&AnyObject>) {
            self.select_word();
        }

        #[unsafe(method(selectAll:))]
        fn select_all(&self, _sender: Option<&AnyObject>) {
            self.select_everything();
        }
    }

    unsafe impl NSObjectProtocol for TextInputView {}

    unsafe impl UIEditMenuInteractionDelegate for TextInputView {
        #[unsafe(method_id(editMenuInteraction:menuForConfiguration:suggestedActions:))]
        fn menu_for(
            &self,
            _menu: &UIEditMenuInteraction,
            _configuration: &UIEditMenuConfiguration,
            suggested: &NSArray<UIMenuElement>,
        ) -> Option<Retained<UIMenu>> {
            self.menu_with_plain_paste(suggested)
        }

        #[unsafe(method(editMenuInteraction:targetRectForConfiguration:))]
        fn menu_target_rect(
            &self,
            _menu: &UIEditMenuInteraction,
            _configuration: &UIEditMenuConfiguration,
        ) -> NSRect {
            self.shown_menu_target()
        }

        #[unsafe(method(editMenuInteraction:willPresentMenuForConfiguration:animator:))]
        fn will_present_menu(
            &self,
            _menu: &UIEditMenuInteraction,
            _configuration: &UIEditMenuConfiguration,
            _animator: &ProtocolObject<dyn UIEditMenuInteractionAnimating>,
        ) {
            self.menu_comes();
        }

        #[unsafe(method(editMenuInteraction:willDismissMenuForConfiguration:animator:))]
        fn will_dismiss_menu(
            &self,
            _menu: &UIEditMenuInteraction,
            _configuration: &UIEditMenuConfiguration,
            _animator: &ProtocolObject<dyn UIEditMenuInteractionAnimating>,
        ) {
            self.menu_goes();
        }
    }

    unsafe impl UITextSelectionDisplayInteractionDelegate for TextInputView {}

    unsafe impl UITextInputTraits for TextInputView {
        #[unsafe(method(autocapitalizationType))]
        fn autocapitalization_type(&self) -> UITextAutocapitalizationType {
            match self.ivars().hints.borrow().capitalization {
                CapitalizationMode::Sentences => UITextAutocapitalizationType::Sentences,
                CapitalizationMode::Words => UITextAutocapitalizationType::Words,
                CapitalizationMode::Characters => UITextAutocapitalizationType::AllCharacters,
                _ => UITextAutocapitalizationType::None,
            }
        }

        #[unsafe(method(autocorrectionType))]
        fn autocorrection_type(&self) -> UITextAutocorrectionType {
            match self.corrects() {
                true => UITextAutocorrectionType::Default,
                false => UITextAutocorrectionType::No,
            }
        }

        #[unsafe(method(spellCheckingType))]
        fn spell_checking_type(&self) -> UITextSpellCheckingType {
            match self.corrects() {
                true => UITextSpellCheckingType::Default,
                false => UITextSpellCheckingType::No,
            }
        }

        #[unsafe(method(smartQuotesType))]
        fn smart_quotes_type(&self) -> UITextSmartQuotesType {
            match self.corrects() {
                true => UITextSmartQuotesType::Default,
                false => UITextSmartQuotesType::No,
            }
        }

        #[unsafe(method(smartDashesType))]
        fn smart_dashes_type(&self) -> UITextSmartDashesType {
            match self.corrects() {
                true => UITextSmartDashesType::Default,
                false => UITextSmartDashesType::No,
            }
        }

        #[unsafe(method(smartInsertDeleteType))]
        fn smart_insert_delete_type(&self) -> UITextSmartInsertDeleteType {
            match self.corrects() {
                true => UITextSmartInsertDeleteType::Default,
                false => UITextSmartInsertDeleteType::No,
            }
        }

        /// UIKit marks what it predicts, which would look like a text being composed.
        #[unsafe(method(inlinePredictionType))]
        fn inline_prediction_type(&self) -> UITextInlinePredictionType {
            UITextInlinePredictionType::No
        }

        #[unsafe(method(keyboardType))]
        fn keyboard_type(&self) -> UIKeyboardType {
            match self.ivars().input_type.get() {
                InputType::Number => UIKeyboardType::ASCIICapableNumberPad,
                // The pad for decimal numbers has no minus.
                InputType::Decimal => UIKeyboardType::NumbersAndPunctuation,
                _ => UIKeyboardType::Default,
            }
        }

        #[unsafe(method(returnKeyType))]
        fn return_key_type(&self) -> UIReturnKeyType {
            match self.ivars().input_type.get() {
                InputType::Search => UIReturnKeyType::Search,
                _ => UIReturnKeyType::Default,
            }
        }

        #[unsafe(method(isSecureTextEntry))]
        fn is_secure_text_entry(&self) -> bool {
            self.ivars().input_type.get() == InputType::Password
        }
    }

    unsafe impl UIKeyInput for TextInputView {
        #[unsafe(method(hasText))]
        fn has_text(&self) -> bool {
            self.document().len() > 0
        }

        #[unsafe(method(insertText:))]
        fn insert_text(&self, text: &NSString) {
            let text = text_of(text);
            let document = self.document();
            // The keyboard also inserts nothing after the cursor has moved. That deletes nothing.
            if text.is_empty() && document.marked.is_none() {
                return;
            }
            // The next letter takes the bubble at the word before away.
            if text.contains(char::is_alphanumeric) {
                self.ivars().bubble_fades.stop();
            }
            let replaced = document.marked.clone().unwrap_or_else(|| document.selection());
            self.edit(Some(document.with(&replaced, &text)), || {
                let is_key = text.chars().count() == 1;
                // Return and Tab end a composition, while a letter takes its place.
                if is_key && text.chars().all(char::is_control) {
                    self.commit_marked(&document);
                } else if !is_key || document.marked.is_some() {
                    return self.commit(&text, None);
                }
                self.press(&text);
            });
        }

        #[unsafe(method(deleteBackward))]
        fn delete_backward(&self) {
            // As in UIKit's own fields, what is being composed goes as a whole. The keyboard
            // composes the rest again to take a single letter of it back.
            if self.document().marked.is_some() {
                return self.mark("", NSRange::new(0, 0));
            }
            self.ivars().bubble_fades.stop();
            self.edit(None, || self.press(&key_codes::Backspace.to_string()));
        }
    }

    unsafe impl UITextInput for TextInputView {
        #[unsafe(method_id(textInRange:))]
        fn text_in_range(&self, range: &UITextRange) -> Option<Retained<NSString>> {
            offsets_of(range).map(|range| self.document().string_in(&range))
        }

        #[unsafe(method(replaceRange:withText:))]
        fn replace_range(&self, range: &UITextRange, text: &NSString) {
            let Some(range) = offsets_of(range) else { return };
            let text = text_of(text);
            let document = self.document();
            if document.part(&range) != text {
                let client = self.ivars().client.clone();
                self.ivars().touches.borrow_mut().word_is_corrected(client, Instant::now());
                self.take_bubble_away();
            } else if document.marked.is_none() {
                // The keyboard also puts a right word in its own place, which would cost that its
                // formatting.
                return self.select(range.end..range.end);
            }
            self.edit(Some(document.with(&range, &text)), || {
                self.commit_marked(&document);
                let [start, end] =
                    [range.start, range.end].map(|at| document.after_composition(at));
                self.commit(&text, Some(start..end));
            });
        }

        #[unsafe(method_id(selectedTextRange))]
        fn selected_text_range(&self) -> Option<Retained<UITextRange>> {
            let selection = self.document().selection();
            Some(TextRange::between(selection.start, selection.end, self.mtm()))
        }

        #[unsafe(method(setSelectedTextRange:))]
        fn set_selected_text_range(&self, range: Option<&UITextRange>) {
            if let Some(range) = range.and_then(offsets_of) {
                self.select(range);
            }
        }

        #[unsafe(method_id(markedTextRange))]
        fn marked_text_range(&self) -> Option<Retained<UITextRange>> {
            let marked = self.document().marked.clone();
            marked.map(|marked| TextRange::between(marked.start, marked.end, self.mtm()))
        }

        #[unsafe(method_id(markedTextStyle))]
        fn marked_text_style(&self) -> Option<Retained<NSDictionary<NSAttributedStringKey, AnyObject>>> {
            None
        }

        #[unsafe(method(setMarkedTextStyle:))]
        fn set_marked_text_style(&self, _style: Option<&NSDictionary<NSAttributedStringKey, AnyObject>>) {}

        #[unsafe(method(setMarkedText:selectedRange:))]
        fn set_marked_text(&self, text: Option<&NSString>, selected: NSRange) {
            self.mark(&text.map(text_of).unwrap_or_default(), selected);
        }

        #[unsafe(method(setAttributedMarkedText:selectedRange:))]
        fn set_attributed_marked_text(&self, text: Option<&NSAttributedString>, selected: NSRange) {
            self.mark(&text.map(|text| text_of(&text.string())).unwrap_or_default(), selected);
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.end_composition();
        }

        #[unsafe(method_id(beginningOfDocument))]
        fn beginning_of_document(&self) -> Retained<UITextPosition> {
            TextPosition::at(0, self.mtm())
        }

        #[unsafe(method_id(endOfDocument))]
        fn end_of_document(&self) -> Retained<UITextPosition> {
            TextPosition::at(self.document().len(), self.mtm())
        }

        // UIKit also asks this and the next one about no place at all, as Compose has found:
        // <https://github.com/JetBrains/compose-multiplatform-core/blob/jb-main/compose/ui/ui/src/iosMain/kotlin/androidx/compose/ui/window/ComposeTextInputView.ios.kt>
        #[unsafe(method_id(textRangeFromPosition:toPosition:))]
        fn text_range(&self, from: Option<&UITextPosition>, to: Option<&UITextPosition>) -> Option<Retained<UITextRange>> {
            from.and_then(offset_of)
                .zip(to.and_then(offset_of))
                .map(|(from, to)| TextRange::between(from, to, self.mtm()))
        }

        #[unsafe(method_id(positionFromPosition:offset:))]
        fn position_from_offset(&self, position: Option<&UITextPosition>, offset: NSInteger) -> Option<Retained<UITextPosition>> {
            position
                .and_then(offset_of)
                .and_then(|from| from.checked_add_signed(offset))
                .filter(|to| *to <= self.document().len())
                .map(|to| TextPosition::at(to, self.mtm()))
        }

        // Past the ends of the text that is the end, as in UIKit's own text views.
        #[unsafe(method_id(positionFromPosition:inDirection:offset:))]
        fn position_in_direction(
            &self,
            position: &UITextPosition,
            direction: UITextLayoutDirection,
            offset: NSInteger,
        ) -> Option<Retained<UITextPosition>> {
            let to = offset_of(position).and_then(|from| match direction {
                UITextLayoutDirection::Left => Some(self.letters_to_the_right(from, -offset)),
                UITextLayoutDirection::Right => Some(self.letters_to_the_right(from, offset)),
                UITextLayoutDirection::Up => self.lines_down(from, -offset),
                _ => self.lines_down(from, offset),
            });
            to.map(|to| TextPosition::at(to, self.mtm()))
        }

        #[unsafe(method(comparePosition:toPosition:))]
        fn compare_position(&self, position: Option<&UITextPosition>, other: Option<&UITextPosition>) -> NSComparisonResult {
            position.and_then(offset_of).cmp(&other.and_then(offset_of)).into()
        }

        #[unsafe(method(offsetFromPosition:toPosition:))]
        fn offset_from_position(&self, from: &UITextPosition, to: &UITextPosition) -> NSInteger {
            match (offset_of(from), offset_of(to)) {
                (Some(from), Some(to)) => to as NSInteger - from as NSInteger,
                _ => 0,
            }
        }

        #[unsafe(method_id(inputDelegate))]
        fn input_delegate(&self) -> Option<Retained<ProtocolObject<dyn UITextInputDelegate>>> {
            self.ivars().input_delegate.borrow().load()
        }

        #[unsafe(method(setInputDelegate:))]
        fn set_input_delegate(&self, delegate: Option<&ProtocolObject<dyn UITextInputDelegate>>) {
            self.ivars().input_delegate.replace(delegate.map(WeakId::new).unwrap_or_default());
        }

        #[unsafe(method_id(tokenizer))]
        fn tokenizer(&self) -> Retained<ProtocolObject<dyn UITextInputTokenizer>> {
            let tokenizer = self.ivars().tokenizer.get_or_init(|| Tokenizer::new(self));
            ProtocolObject::from_retained(tokenizer.clone())
        }

        #[unsafe(method_id(positionWithinRange:farthestInDirection:))]
        fn farthest_position(&self, range: &UITextRange, direction: UITextLayoutDirection) -> Option<Retained<UITextPosition>> {
            offsets_of(range).map(|range| {
                let backward = self.is_backward(range.start, direction);
                TextPosition::at(if backward { range.start } else { range.end }, self.mtm())
            })
        }

        #[unsafe(method_id(characterRangeByExtendingPosition:inDirection:))]
        fn extended_position(&self, position: &UITextPosition, direction: UITextLayoutDirection) -> Option<Retained<UITextRange>> {
            offset_of(position).map(|from| {
                let count = if self.is_backward(from, direction) { -1 } else { 1 };
                TextRange::between(from, self.document().letters_from(from, count), self.mtm())
            })
        }

        #[unsafe(method(baseWritingDirectionForPosition:inDirection:))]
        fn base_writing_direction(&self, _position: &UITextPosition, _direction: UITextStorageDirection) -> NSWritingDirection {
            NSWritingDirection::Natural
        }

        #[unsafe(method(setBaseWritingDirection:forRange:))]
        fn set_base_writing_direction(&self, _direction: NSWritingDirection, _range: &UITextRange) {}

        #[unsafe(method(firstRectForRange:))]
        fn first_rect(&self, range: &UITextRange) -> NSRect {
            let Some(range) = offsets_of(range) else { return NSRect::ZERO };
            let start = self.caret(range.start, TextCursorAffinity::NextCharacter);
            let end = self.caret(range.end, TextCursorAffinity::PreviousCharacter);
            let width = if start.origin.y == end.origin.y { end.origin.x - start.origin.x } else { 0. };
            // The candidates for a composition only show beside a rectangle that isn't empty.
            NSRect::new(
                NSPoint::new(start.origin.x + width.min(0.), start.origin.y),
                NSSize::new(width.abs().max(1.), start.size.height),
            )
        }

        #[unsafe(method(caretRectForPosition:))]
        fn caret_rect(&self, position: &UITextPosition) -> NSRect {
            offset_of(position)
                .map_or(NSRect::ZERO, |at| self.caret(at, TextCursorAffinity::NextCharacter))
        }

        #[unsafe(method_id(selectionRectsForRange:))]
        fn selection_rects_for_range(&self, range: &UITextRange) -> Retained<NSArray<UITextSelectionRect>> {
            self.selection_rects(offsets_of(range).unwrap_or_default())
        }

        #[unsafe(method_id(closestPositionToPoint:))]
        fn closest_position(&self, point: NSPoint) -> Option<Retained<UITextPosition>> {
            self.offset_at(point).map(|at| TextPosition::at(at, self.mtm()))
        }

        #[unsafe(method_id(closestPositionToPoint:withinRange:))]
        fn closest_position_in_range(&self, point: NSPoint, range: &UITextRange) -> Option<Retained<UITextPosition>> {
            self.offset_at(point)
                .zip(offsets_of(range))
                .map(|(at, range)| TextPosition::at(at.clamp(range.start, range.end), self.mtm()))
        }

        #[unsafe(method_id(characterRangeAtPoint:))]
        fn character_range(&self, point: NSPoint) -> Option<Retained<UITextRange>> {
            self.letter_at(point)
                .map(|letter| TextRange::between(letter.start, letter.end, self.mtm()))
        }
    }
);

impl TextInputView {
    fn new(
        window_adapter: Weak<WinitWindowAdapter>,
        client: ItemWeak,
        touches: Rc<RefCell<Touches<ItemWeak>>>,
        content_view: &UIView,
    ) -> Retained<Self> {
        let this = Self::alloc(content_view.mtm()).set_ivars(TextInputViewIvars {
            window_adapter,
            client,
            touches,
            document: RefCell::new(Rc::new(Document::new("", 0, 0, ("", 0..0)))),
            selected_in_marked: Default::default(),
            input_type: Cell::new(InputType::Text),
            hints: Default::default(),
            input_delegate: Default::default(),
            tokenizer: Default::default(),
            edits: Default::default(),
            drags: Default::default(),
            untold: Default::default(),
            is_past: Default::default(),
            is_left: Default::default(),
            keyboard_goes: Default::default(),
            bubble_fades: Default::default(),
            menu: Default::default(),
            menu_of_text: Default::default(),
            menu_due: Default::default(),
            handles: Default::default(),
            ends: Default::default(),
            loupe: Default::default(),
        });
        let this: Retained<Self> =
            unsafe { msg_send![super(this), initWithFrame: content_view.bounds()] };
        this.setAutoresizingMask(
            UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight,
        );
        content_view.addSubview(&this);
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &this,
                sel!(slintKeyboardWillHide:),
                Some(UIKeyboardWillHideNotification),
                None,
            );
        }
        this
    }

    /// The text input has lost the focus, or the view gives way to that of another one. It can
    /// still have the keyboard for a moment.
    fn leave(&self) {
        self.ivars().is_left.set(true);
        self.take_menu_away();
        self.hide_loupe();
        self.end_drag();
        // The handles go at once.
        self.setAlpha(0.);
    }

    fn take_menu_away(&self) {
        // UIKit may not say any more that the menu of a view without a window went.
        if self.hide_menu() {
            self.menu_goes();
        }
    }

    /// The keyboard goes, and the view had to give it up while its text input has the focus. With
    /// the key that an iPad's keyboard has for that the text input loses the focus, as UIKit's own
    /// fields do and as in WebKit. Behind a file picker, a question or another application the focus
    /// stays, as iOS brings the keyboard back by itself. An application that shows beside this one on
    /// an iPad takes the keyboard without hiding it, and the focus stays as well. So it does when iOS
    /// takes the keyboard as an iPhone Duo is opened or closed. iOS says then that it isn't this
    /// application's that goes, and gives it back to the view later.
    ///
    /// The text input for a password always keeps the focus. The search in iOS's list of passwords
    /// takes the keyboard, and what is chosen there is written into this view. The window presents
    /// nothing then, as the list belongs to the keyboard.
    fn keyboard_went(&self) {
        if self.is_password() {
            return;
        }
        let Some(adapter) = self.ivars().window_adapter.upgrade() else { return };
        let view = WeakId::from(self);
        // Another view may only have it for a moment, as in `finish_composition`.
        let context = WindowInner::from_pub(adapter.window()).context();
        context.single_shot(Default::default(), move || {
            let Some(view) = view.load() else { return };
            let shows = view.window().is_some_and(|window| {
                let root = window.rootViewController();
                window.isKeyWindow()
                    && root.is_none_or(|root| root.presentedViewController().is_none())
            });
            if shows && !view.isFirstResponder() && super::is_active() {
                view.with_text_input(|_, item, adapter| {
                    WindowInner::from_pub(adapter.window()).set_focus_item(
                        item,
                        false,
                        FocusReason::Programmatic,
                    );
                });
            }
        });
    }

    fn document(&self) -> Rc<Document> {
        self.ivars().document.borrow().clone()
    }

    fn is_composing(&self) -> bool {
        self.document().marked.is_some()
    }

    /// Runs `f` with the text input of this view, while text can be written in it.
    fn with_text_input<R>(
        &self,
        f: impl FnOnce(Pin<&TextInput>, &ItemRc, &Rc<dyn WindowAdapter>) -> R,
    ) -> Option<R> {
        if self.ivars().is_past.get() || self.ivars().is_left.get() {
            return None;
        }
        let adapter = self.ivars().window_adapter.upgrade()?;
        let item = self.ivars().client.upgrade()?;
        let text_input = item.downcast::<TextInput>()?;
        let text_input = text_input.as_pin_ref();
        if !text_input.has_focus() || text_input.read_only() {
            return None;
        }
        Some(f(text_input, &item, &WindowInner::from_pub(adapter.window()).window_adapter()))
    }

    /// Takes over what the text input shows, and tells UIKit if something else than UIKit has
    /// changed that.
    fn read_text_input(&self) {
        let (start, end) = self.ivars().selected_in_marked.get();
        let Some((document, input_type, hints)) = self.with_text_input(|input, _, _| {
            let (text, composing) = (input.text(), input.preedit_text());
            // They are places in what is composed next, which the text input may not have yet.
            let selected = composing.floor_char_boundary(start)..composing.floor_char_boundary(end);
            let (cursor, anchor) = (input.cursor_position(&text), input.anchor_position(&text));
            let document = Document::new(&text, cursor, anchor, (&composing, selected));
            let mut hints = input.input_method_hints();
            // Letters that are hidden can't be corrected, and neither can digits.
            if !matches!(input.input_type(), InputType::Text | InputType::Search) {
                hints.capitalization = CapitalizationMode::None;
                hints.auto_correct = false;
            }
            (document, input.input_type(), hints)
        }) else {
            return;
        };

        let last = self.ivars().document.replace(Rc::new(document));
        let document = self.document();
        if *document != *last {
            self.hide_menu();
            let of_text = !document.has_text_of(&last);
            let is_told = self.ivars().edits.get() || (self.ivars().drags.get() && !of_text);
            if !is_told && self.isFirstResponder() {
                self.tell_later(last, of_text);
            }
        }

        let other_type = self.ivars().input_type.replace(input_type) != input_type;
        let other_hints = self.ivars().hints.replace(hints.clone()) != hints;
        if (other_type || other_hints) && self.isFirstResponder() {
            self.reloadInputViews();
        }
    }

    /// Has something else than UIKit change the selection, or also the text, and tells UIKit. It has
    /// to hear of that before, as the keyboard then does what it still holds back for the word at
    /// the cursor, such as a correction.
    fn change(&self, of_text: bool, change: impl FnOnce()) {
        if self.ivars().edits.get() {
            return change();
        }
        self.end_drag();
        self.tell();
        // The application may take the focus away and this view with it.
        let this = self.retain();
        this.tell_delegate(of_text, false);
        let known = this.document();
        this.ivars().edits.set(true);
        change();
        this.read_text_input();
        this.ivars().edits.set(false);
        this.tell_delegate(of_text, true);
        // A tap can also end a composition, or press a button that changes the text.
        if !of_text && !this.document().has_text_of(&known) {
            this.tell_later(known, true);
        }
    }

    /// A finger starts to drag the cursor or an end of the selection. UIKit hears of all that comes
    /// of it as of one change, as from its own text views: for each one that it is told of, the
    /// keyboard can take longer than the finger does to its next movement.
    fn begin_drag(&self) {
        if self.isFirstResponder() && !self.ivars().drags.replace(true) {
            self.tell();
            self.tell_delegate(false, false);
        }
    }

    fn end_drag(&self) {
        if self.ivars().drags.get() {
            self.read_text_input();
            self.ivars().drags.set(false);
            self.tell_delegate(false, true);
        }
    }

    fn tell_delegate(&self, of_text: bool, is_done: bool) {
        let Some(delegate) = self.ivars().input_delegate.borrow().load() else { return };
        let this: &ProtocolObject<dyn UITextInput> = ProtocolObject::from_ref(self);
        if is_done {
            delegate.selectionDidChange(Some(this));
            if of_text {
                delegate.textDidChange(Some(this));
            }
        } else {
            if of_text {
                delegate.textWillChange(Some(this));
            }
            delegate.selectionWillChange(Some(this));
        }
    }

    /// Tells UIKit of a change that the application has made, once the window is done with that, as
    /// UIKit asks for places in the text right away. Until then it takes the text for `known`.
    fn tell_later(&self, known: Rc<Document>, of_text: bool) {
        if let Some(untold) = &mut *self.ivars().untold.borrow_mut() {
            untold.of_text |= of_text;
            return;
        }
        let Some(adapter) = self.ivars().window_adapter.upgrade() else { return };
        self.ivars().untold.replace(Some(Untold { known, of_text }));
        let this = self.retain();
        WindowInner::from_pub(adapter.window())
            .context()
            .single_shot(Default::default(), move || this.tell());
    }

    /// Tells UIKit of a change that is made already.
    fn tell(&self) {
        let Some(Untold { known, of_text }) = self.ivars().untold.take() else { return };
        // What the keyboard holds back for the text as it was comes too late.
        let document = self.ivars().document.replace(known);
        self.ivars().is_past.set(true);
        self.tell_delegate(of_text, false);
        self.ivars().is_past.set(false);
        self.ivars().document.replace(document);
        self.tell_delegate(of_text, true);
    }

    /// Hands on a change that UIKit makes. If the text input made something else of it than
    /// `expected`, as the application may have, UIKit is told.
    fn edit(&self, expected: Option<Document>, change: impl FnOnce()) {
        if self.with_text_input(|_, _, _| ()).is_none() {
            return;
        }
        // The application may take the focus away and this view with it.
        let this = self.retain();
        let edits = this.ivars().edits.replace(true);
        change();
        this.read_text_input();
        this.ivars().edits.set(edits);
        if let Some(expected) = expected.filter(|expected| *expected != *this.document()) {
            this.tell_later(Rc::new(expected), true);
        }
    }

    fn dispatch(&self, event: InternalKeyEvent) {
        if let Some(adapter) = self.ivars().window_adapter.upgrade() {
            adapter.window().dispatch_event(i_slint_core::platform::WindowEvent::internal(event));
        }
    }

    fn key(&self, text: &str, event_type: KeyEventType) {
        let mut key_event = KeyEvent::default();
        key_event.text = text.into();
        self.dispatch(InternalKeyEvent { event_type, key_event, ..Default::default() });
    }

    /// Types a letter as a key does.
    fn press(&self, text: &str) {
        self.key(text, KeyEventType::KeyPressed);
        self.key(text, KeyEventType::KeyReleased);
    }

    /// Puts a text in place of the composition or the selection, or else of a range.
    fn commit(&self, text: &str, range: Option<Range<usize>>) {
        let mut key_event = KeyEvent::default();
        key_event.text = text.into();
        self.dispatch(InternalKeyEvent {
            event_type: KeyEventType::CommitComposition,
            key_event,
            replacement_range: range.and_then(|range| self.bytes_from_cursor(range)),
            ..Default::default()
        });
    }

    /// Ends a composition with the text as it is.
    fn commit_marked(&self, document: &Document) {
        if let Some(composed) = document.composed() {
            self.commit(&composed, None);
        }
    }

    /// Like [`Self::commit_marked`]. As in UIKit's own fields, the cursor stays where it was in what
    /// was composed.
    fn end_composition(&self) {
        let document = self.document();
        let cursor = document.selection().start;
        self.edit(None, || {
            self.commit_marked(&document);
            if document.marked.as_ref().is_some_and(|marked| cursor < marked.end) {
                self.read_text_input();
                let cursor = document.after_composition(cursor);
                self.select_between(cursor, cursor);
            }
        });
    }

    /// Has the keyboard end a composition as it does where UIKit's own fields lose the cursor: with
    /// what was typed so far for Pinyin, with the first of its words for Zhuyin. It only does so for
    /// a view that stops being the first responder, and stays on the screen if another one takes
    /// over, which is here for no longer than that.
    fn finish_composition(&self) {
        // UIKit is just writing to it.
        if self.ivars().edits.get() {
            return self.end_composition();
        }
        // The application may take the focus away and this view with it.
        let this = self.retain();
        this.end_drag();
        this.tell();
        let ivars = this.ivars();
        if let Some(adapter) = ivars.window_adapter.upgrade()
            && let Some(content_view) = this.superview()
            && this.isFirstResponder()
            && this.window().is_some_and(|window| window.isKeyWindow())
            && !super::is_in_background()
        {
            let (client, touches) = (ivars.client.clone(), ivars.touches.clone());
            let other = Self::new(ivars.window_adapter.clone(), client, touches, &content_view);
            // The keyboard keeps its keys for it.
            other.ivars().input_type.set(ivars.input_type.get());
            other.ivars().hints.replace(ivars.hints.borrow().clone());
            other.ivars().hints.borrow_mut().capitalization = CapitalizationMode::None;
            other.becomeFirstResponder();
            // Only now, as a view that was left refuses the keyboard.
            other.leave();
            adapter.input_method.bring_keyboard();
            other.removeFromSuperview();
        }
        if this.is_composing() {
            this.change(false, || this.end_composition());
        }
    }

    /// Composes a text, in place of the one so far or else of the selection.
    fn mark(&self, text: &str, selected: NSRange) {
        let document = self.document();
        if text.is_empty() && document.marked.is_none() {
            return;
        }
        self.ivars().bubble_fades.stop();
        let [start, end] = [selected.location, selected.location.saturating_add(selected.length)]
            .map(|offset| utf16_offset_to_byte_offset_clamped(text, offset));
        // Slint itself would leave the selection until the composition is done.
        let selection = Some(document.selection())
            .filter(|selection| document.marked.is_none() && !selection.is_empty());
        let is_same = document.marked.as_ref().is_some_and(|marked| document.part(marked) == text);
        self.edit(None, || {
            self.ivars().selected_in_marked.set((start, end));
            self.dispatch(InternalKeyEvent {
                event_type: KeyEventType::UpdateComposition,
                preedit_text: text.into(),
                preedit_selection: Some(start as i32..end as i32),
                replacement_range: selection
                    .and_then(|selection| self.bytes_from_cursor(selection)),
                ..Default::default()
            });
            // An application that draws the text itself sees that something else is composed, but
            // not that the cursor moves in the same. It hears once more where that is.
            if is_same {
                self.with_text_input(|input, item, window_adapter| {
                    let (anchor, cursor) =
                        (input.anchor_position_byte_offset(), input.cursor_position_byte_offset());
                    input.set_selection_offsets(window_adapter, item, anchor, cursor);
                });
            }
        });
    }

    /// A range as Slint takes it, in bytes from the cursor.
    fn bytes_from_cursor(&self, range: Range<usize>) -> Option<Range<i32>> {
        self.with_text_input(|input, _, _| {
            let text = input.text();
            let cursor = input.cursor_position(&text) as i32;
            let from_cursor = |at| utf16_offset_to_byte_offset_clamped(&text, at) as i32 - cursor;
            from_cursor(range.start)..from_cursor(range.end)
        })
    }

    fn select(&self, range: Range<usize>) {
        let document = self.document();
        if range == document.selection() {
            return;
        }
        if let Some(marked) = &document.marked
            && marked.start <= range.start
            && range.end <= marked.end
        {
            let selected = NSRange::new(range.start - marked.start, range.end - range.start);
            return self.mark(document.part(marked), selected);
        }
        // The end that stays is the one the selection began at.
        match range.end == document.anchor {
            true => self.select_between(range.end, range.start),
            false => self.select_between(range.start, range.end),
        }
    }

    fn select_between(&self, anchor: usize, cursor: usize) {
        let document = self.document();
        self.edit(None, || {
            self.commit_marked(&document);
            self.with_text_input(|input, item, window_adapter| {
                let text = input.text();
                let [anchor, cursor] = [anchor, cursor]
                    .map(|offset| document.after_composition(offset))
                    .map(|offset| utf16_offset_to_byte_offset_clamped(&text, offset) as i32);
                input.set_selection_offsets(window_adapter, item, anchor, cursor);
            });
        });
    }

    /// Takes away the bubble that iOS shows at a word before it corrects that. Once it has faded, iOS
    /// leaves it over the word, where nobody sees it and every finger lands on it, until UIKit hears
    /// of another change.
    fn take_bubble_away(&self) {
        let this = WeakId::new(self);
        self.ivars().bubble_fades.start(TimerMode::SingleShot, BUBBLE_FADES, move || {
            let Some(this) = this.load() else { return };
            // It may end a dictation.
            let language = this.textInputMode().and_then(|mode| mode.primaryLanguage());
            if language.is_none_or(|language| text_of(&language) != "dictation") {
                this.change(true, || {});
            }
        });
    }

    fn corrects(&self) -> bool {
        self.ivars().hints.borrow().auto_correct
    }

    /// How many of UIKit's points a logical pixel of the window has. The window's scale is that of
    /// the view around this one. A view that draws nothing itself has a scale of 1.
    fn points(&self, window_adapter: &Rc<dyn WindowAdapter>) -> f64 {
        let scale = self.superview().map_or(1., |view| view.contentScaleFactor());
        f64::from(window_adapter.window().scale_factor()) / scale
    }

    /// A place in the window as one in this view.
    fn point(&self, position: LogicalPoint) -> NSPoint {
        let points = self.with_text_input(|_, _, adapter| self.points(adapter)).unwrap_or(1.);
        NSPoint::new(f64::from(position.x) * points, f64::from(position.y) * points)
    }

    /// The part of this view that the text shows in, unless something else is open over it.
    fn visible_part(&self) -> Option<NSRect> {
        self.with_text_input(|_, item, window_adapter| {
            // Such as the suggestions for a word that isn't spelled right. A text can also be in
            // what is open itself.
            if let Some(open) =
                WindowInner::from_pub(window_adapter.window()).active_popups().last()
            {
                let parent =
                    |item: &ItemRc| item.parent_item(ParentItemTraversalMode::StopAtPopups);
                let root = std::iter::successors(Some(item.clone()), parent).last()?;
                if !root.is_root_item_of(&open.component) {
                    return None;
                }
            }
            // One that nothing clips has no end of its own.
            let clip = item.clip_rect_in_native_window();
            let (points, size) = (self.points(window_adapter), self.bounds().size);
            let within = |at: f32, end: f64| (f64::from(at) * points).clamp(0., end.max(0.));
            let (x, y) = (within(clip.min_x(), size.width), within(clip.min_y(), size.height));
            Some(NSRect::new(
                NSPoint::new(x, y),
                NSSize::new(
                    within(clip.max_x(), size.width) - x,
                    within(clip.max_y(), size.height) - y,
                ),
            ))
        })?
    }

    /// Where the cursor would show at a place in the text, beside the letter after or before it.
    fn caret(&self, offset: usize, beside: TextCursorAffinity) -> NSRect {
        self.caret_of(|input, item, window_adapter| {
            let at = self.document().byte_offset(offset);
            input.shown_cursor_rect(at, beside, window_adapter, item)
        })
    }

    /// Where the cursor shows. Where a line goes on in the next one without a space, the same place
    /// in the text is at the end of the one and at the start of the other.
    fn cursor_rect(&self) -> NSRect {
        let document = self.document();
        if document.marked.is_some() {
            return self.caret(document.cursor, TextCursorAffinity::NextCharacter);
        }
        self.caret_of(|input, item, window_adapter| {
            input.shown_cursor_and_anchor(window_adapter, item).0
        })
    }

    fn caret_of(
        &self,
        caret: impl FnOnce(Pin<&TextInput>, &ItemRc, &Rc<dyn WindowAdapter>) -> LogicalRect,
    ) -> NSRect {
        self.with_text_input(|input, item, window_adapter| {
            let caret = caret(input, item, window_adapter);
            let origin =
                item.map_to_native_window(item.geometry().origin) + caret.origin.to_vector();
            let points = self.points(window_adapter);
            let [x, y, width, height] = [origin.x, origin.y, caret.width(), caret.height()]
                .map(|length| f64::from(length) * points);
            NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
        })
        .unwrap_or(NSRect::ZERO)
    }

    /// The place in the text that is closest to a point of this view.
    fn offset_at(&self, point: NSPoint) -> Option<usize> {
        self.with_text_input(|input, item, window_adapter| {
            let points = self.points(window_adapter);
            let [x, y] = [point.x, point.y].map(|length| (length / points) as f32);
            let origin = item.map_to_native_window(item.geometry().origin);
            let position = LogicalPoint::new(x, y) - origin.to_vector();
            let (at, _) = input.byte_offset_for_shown_position(position, window_adapter, item);
            // The text input may have a longer text by now.
            let text = &self.document().text;
            byte_offset_to_utf16_offset(text, text.floor_char_boundary(at))
        })
    }

    /// The letter that a point is on, or else the nearest one.
    fn letter_at(&self, point: NSPoint) -> Option<Range<usize>> {
        let at = self.offset_at(point)?;
        let document = self.document();
        let after = at..document.letters_from(at, 1);
        let before = document.letters_from(at, -1)..at;
        let letters = || [&after, &before].into_iter().filter(|letter| !letter.is_empty());
        let is_on = |letter: &&Range<usize>| {
            let start = self.caret(letter.start, TextCursorAffinity::NextCharacter);
            let end = self.caret(letter.end, TextCursorAffinity::PreviousCharacter);
            let (x, to_x) = (start.origin.x, end.origin.x);
            is_same_line(start, end) && (x.min(to_x)..x.max(to_x)).contains(&point.x)
        };
        letters().find(is_on).or_else(|| letters().next()).cloned()
    }

    /// The line with the letter after or before a place, as the text is laid out.
    fn line_at(&self, offset: usize, beside: TextCursorAffinity) -> Option<Range<usize>> {
        self.line_through(middle(self.caret(offset, beside)))
    }

    /// The line that the text has at some height of this view.
    fn line_through(&self, y: f64) -> Option<Range<usize>> {
        // A field with a single one can have more of it than the window is wide.
        const FAR: f64 = 100_000.;
        let left = self.offset_at(NSPoint::new(-FAR, y))?;
        let right = self.offset_at(NSPoint::new(FAR, y))?;
        Some(left.min(right)..left.max(right))
    }

    /// A place as it is, or the one before it if the cursor would show in the line after `line`
    /// there. That is so where a line ends that goes on in the next one.
    fn within_line(&self, offset: usize, line: NSRect) -> usize {
        let before = self.caret(offset, TextCursorAffinity::PreviousCharacter);
        let after = self.caret(offset, TextCursorAffinity::NextCharacter);
        match !is_same_line(before, after) && is_same_line(before, line) {
            true => self.document().letters_from(offset, -1),
            false => offset,
        }
    }

    /// The place so many lines further down, at the same distance from the side.
    fn lines_down(&self, offset: usize, count: NSInteger) -> Option<usize> {
        let caret = self.caret(offset, TextCursorAffinity::NextCharacter);
        let y = caret.origin.y + caret.size.height * (count as f64 + 0.5);
        self.offset_at(NSPoint::new(caret.origin.x, y))
    }

    fn letters_to_the_right(&self, offset: usize, count: NSInteger) -> usize {
        let count = if self.is_rtl_at(offset) { -count } else { count };
        self.document().letters_from(offset, count)
    }

    /// Whether the letter after a place, or else the one before it, runs from right to left.
    fn is_rtl_at(&self, offset: usize) -> bool {
        let document = self.document();
        let after = offset..document.letters_from(offset, 1);
        let before = document.letters_from(offset, -1)..offset;
        [after, before].into_iter().find_map(|letter| {
            let start = self.caret(letter.start, TextCursorAffinity::NextCharacter).origin;
            let end = self.caret(letter.end, TextCursorAffinity::PreviousCharacter).origin;
            // The end of a line isn't, and has the next line's start behind it.
            let is_drawn = start.y == end.y && start.x != end.x;
            is_drawn.then_some(end.x < start.x)
        }) == Some(true)
    }

    /// Whether the line at a place starts at its right, as in Arabic and Hebrew, whatever the
    /// letter there is.
    fn starts_at_the_right(&self, offset: usize) -> bool {
        self.line_at(offset, TextCursorAffinity::PreviousCharacter).is_some_and(|line| {
            let start = self.caret(line.start, TextCursorAffinity::NextCharacter).origin;
            let end = self.caret(line.end, TextCursorAffinity::PreviousCharacter).origin;
            end.x < start.x
        })
    }

    fn is_backward(&self, offset: usize, direction: UITextLayoutDirection) -> bool {
        match direction {
            UITextLayoutDirection::Left => !self.is_rtl_at(offset),
            UITextLayoutDirection::Right => self.is_rtl_at(offset),
            _ => direction == UITextLayoutDirection::Up,
        }
    }
}
