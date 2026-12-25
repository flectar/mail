// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! What a finger on a text means to the edit menu of iOS. The text itself places the cursor and
//! selects.
//!
//! The rules are those of `UITextField` and `UITextView`, as they were seen on iOS 26.5 and 27.2.
//! The menu comes with a double tap, after a selection is dragged, and with a tap that leaves the
//! cursor or the selection as it was, which also puts the menu away again. A finger that is held
//! where the cursor is brings it too. A tap at another place, a finger that is held there or on the
//! selection, and one that scrolls put it away. It also stays away where a finger has the keyboard
//! correct the word that was typed last, as iOS then offers that word again below the text.

use std::ops::Range;
use std::time::{Duration, Instant};

/// A finger that goes on for more logical pixels than this, to a side or up or down, scrolls or
/// drags, as Slint has it.
const SLACK: f32 = 10.;
/// How long a finger rests until it is held.
pub(crate) const HOLD: Duration = Duration::from_millis(500);
/// How long a text waits for the second tap of a double tap.
const SECOND_TAP: Duration = Duration::from_millis(450);
/// UIKit can act on a finger before that is known here. It puts the menu away when one lands beside
/// it.
const JUST_BEFORE: Duration = Duration::from_millis(100);
/// Another tap could follow the one at the cursor, and select the word.
const AT_CURSOR: Menu = Menu::Show { after: Duration::from_millis(250) };

/// What is selected in the text input that has the focus. `T` tells the inputs apart.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Selected<T> {
    pub(crate) input: T,
    pub(crate) range: Range<usize>,
}

/// What a finger does to the menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Menu {
    Leave,
    Hide,
    Show { after: Duration },
}

struct Finger<T> {
    id: i32,
    landed: Instant,
    start: (f32, f32),
    at: (f32, f32),
    /// What was selected when it came down.
    before: Option<Selected<T>>,
    menu_was_open: bool,
    /// Whether the menu was still to come.
    menu_was_due: bool,
    is_second_tap: bool,
    on_text: bool,
    has_moved: bool,
    /// Whether it had been held before it moved.
    was_held: bool,
    /// Whether the text knows that it is held.
    holds: bool,
}

impl<T> Finger<T> {
    fn is_held(&self, now: Instant) -> bool {
        !self.has_moved && now - self.landed >= HOLD
    }
}

/// The finger that is down, if it is the only one.
pub(crate) struct Touches<T> {
    finger: Option<Finger<T>>,
    last_tap: Option<(Instant, (f32, f32))>,
    menu_open: bool,
    menu_went: Option<Instant>,
    /// When the keyboard corrected a word.
    corrected: Option<Instant>,
}

impl<T> Default for Touches<T> {
    fn default() -> Self {
        Self { finger: None, last_tap: None, menu_open: false, menu_went: None, corrected: None }
    }
}

fn near((x, y): (f32, f32), (other_x, other_y): (f32, f32)) -> bool {
    (x - other_x).abs() <= SLACK && (y - other_y).abs() <= SLACK
}

impl<T: PartialEq> Touches<T> {
    pub(crate) fn menu_came(&mut self) {
        self.menu_open = true;
    }

    pub(crate) fn menu_goes(&mut self, now: Instant) {
        self.menu_open = false;
        self.menu_went = Some(now);
    }

    /// Whether the menu is open, or has just gone for what is done now.
    pub(crate) fn menu_just_went(&self, now: Instant) -> bool {
        self.menu_open || self.menu_went.is_some_and(|went| now - went < JUST_BEFORE)
    }

    pub(crate) fn word_is_corrected(&mut self, now: Instant) {
        self.corrected = Some(now);
    }

    /// Whether a finger that comes down now goes on with the tap before.
    pub(crate) fn taps_again(&self, at: (f32, f32), now: Instant) -> bool {
        self.last_tap.is_some_and(|(lifted, place)| now - lifted < SECOND_TAP && near(at, place))
    }

    pub(crate) fn lands(
        &mut self,
        id: i32,
        at: (f32, f32),
        now: Instant,
        before: Option<Selected<T>>,
        menu_was_due: bool,
    ) {
        let is_second_tap = self.taps_again(at, now);
        self.last_tap = None;
        // Two fingers do something else.
        if self.finger.take().is_some() {
            return;
        }
        self.finger = Some(Finger {
            id,
            landed: now,
            start: at,
            at,
            before,
            menu_was_open: self.menu_just_went(now),
            menu_was_due,
            is_second_tap,
            on_text: false,
            has_moved: false,
            was_held: false,
            holds: false,
        });
    }

    /// The finger has pressed the text, rather than scrolled it or pressed something else.
    pub(crate) fn presses_text(&mut self) {
        if let Some(finger) = &mut self.finger {
            finger.on_text = true;
        }
    }

    pub(crate) fn moves(&mut self, id: i32, at: (f32, f32), now: Instant) -> Menu {
        let Some(finger) = self.finger.as_mut().filter(|finger| finger.id == id) else {
            return Menu::Leave;
        };
        finger.at = at;
        if finger.has_moved || near(at, finger.start) {
            return Menu::Leave;
        }
        finger.was_held = finger.is_held(now);
        finger.has_moved = true;
        Menu::Hide
    }

    /// Whether the finger that is down has now rested for so long that it is held. Says so once.
    pub(crate) fn begins_to_hold(&mut self, now: Instant) -> bool {
        self.finger.as_mut().is_some_and(|finger| {
            finger.is_held(now) && !std::mem::replace(&mut finger.holds, true)
        })
    }

    /// What is selected as the finger is about to do something with the text. That can be another
    /// place than when it came down, as the keyboard first corrects the word that was typed last. A
    /// second tap has done something already.
    pub(crate) fn begins_with(&mut self, before: Option<Selected<T>>) {
        if let Some(finger) = self.finger.as_mut().filter(|finger| !finger.is_second_tap) {
            finger.before = before;
        }
    }

    /// Where a finger is that is held on the text, or was before it moved on.
    pub(crate) fn held_at(&self, now: Instant) -> Option<(f32, f32)> {
        let finger = self.finger.as_ref()?;
        (finger.on_text && (finger.was_held || finger.is_held(now))).then_some(finger.at)
    }

    fn finger(&self, id: i32) -> Option<&Finger<T>> {
        self.finger.as_ref().filter(|finger| finger.id == id)
    }

    /// Whether a finger that has just come down goes on with the tap before.
    pub(crate) fn taps_twice(&self, id: i32) -> bool {
        self.finger(id).is_some_and(|finger| finger.is_second_tap)
    }

    /// Whether the cursor or the selection goes along with a finger that moves.
    pub(crate) fn takes_text_along(&self, id: i32, now: Instant) -> bool {
        self.finger(id).is_some_and(|finger| {
            finger.on_text && (finger.is_second_tap || finger.was_held || finger.is_held(now))
        })
    }

    /// Whether a finger that lifts now has tapped, on the text or on something else.
    pub(crate) fn taps(&self, id: i32, now: Instant) -> bool {
        self.finger(id).is_some_and(|finger| !finger.has_moved && !finger.is_held(now))
    }

    /// Whether the finger that lifts now has tapped the text.
    pub(crate) fn taps_text(&self, id: i32, now: Instant) -> bool {
        self.taps(id, now) && self.finger(id).is_some_and(|finger| finger.on_text)
    }

    /// Where the cursor of a text input was as the finger came down.
    pub(crate) fn cursor_before(&self, input: &T) -> Option<usize> {
        let before = self.finger.as_ref()?.before.as_ref()?;
        (before.input == *input && before.range.is_empty()).then_some(before.range.start)
    }

    /// The finger lifts, and the text has done with it what it does.
    pub(crate) fn lifts(&mut self, id: i32, now: Instant, after: Option<Selected<T>>) -> Menu {
        let Some(finger) = self.finger.take_if(|finger| finger.id == id) else {
            return Menu::Leave;
        };
        let is_held = finger.is_held(now);
        let corrects = self.corrected.is_some_and(|then| then + JUST_BEFORE > finger.landed);
        if !finger.has_moved && !is_held {
            self.last_tap = Some((now, finger.start));
        }
        let is_same = finger.before.is_some() && finger.before == after;
        let Some(range) = after.map(|after| after.range) else {
            return Menu::Leave;
        };
        let selects = finger.on_text && !range.is_empty() && (!is_same || finger.is_second_tap);
        if selects {
            return Menu::Show { after: Duration::ZERO };
        }
        if finger.has_moved {
            // A text that was scrolled gets the menu of its selection back.
            let had_menu = finger.menu_was_open || finger.menu_was_due;
            return match had_menu && is_same && !range.is_empty() {
                true => Menu::Show { after: Duration::from_millis(100) },
                false => Menu::Hide,
            };
        }
        match finger.on_text && is_same && !corrects {
            false => Menu::Hide,
            true if range.is_empty() && is_held => AT_CURSOR,
            true if finger.menu_was_open => Menu::Hide,
            true if range.is_empty() => AT_CURSOR,
            true => Menu::Show { after: Duration::ZERO },
        }
    }

    /// The system takes the touch for something else.
    pub(crate) fn is_cancelled(&mut self, id: i32) {
        self.finger.take_if(|finger| finger.id == id);
    }
}
