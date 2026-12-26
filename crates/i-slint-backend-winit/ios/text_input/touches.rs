// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! What a finger on a text means to the edit menu of iOS. The text itself places the cursor and
//! selects.
//!
//! The rules are those of `UITextField` and `UITextView`, as they were seen on iOS 18.6, 26.5 and
//! 27.2. The menu comes with a double tap, after a selection is dragged, and with a tap that leaves
//! the cursor or the selection as it was, which also puts the menu away again. A tap at another
//! place, a finger that is held there or on the selection, and one that scrolls put it away. It also
//! stays away where a finger has the keyboard correct the word that was typed last, as iOS then
//! offers that word again below the text.
//!
//! A finger near the cursor soon has that, and takes it along as it goes on. To one that is held
//! elsewhere the cursor comes first. The menu comes if the cursor is back in its place as the finger
//! lifts.
//!
//! While something is being composed there is no menu. A finger near that moves the cursor inside of
//! it, and a tap farther away ends it. No other finger means anything to the text then.

use std::ops::Range;
use std::time::{Duration, Instant};

/// A finger that goes on for more logical pixels than this, to a side or up or down, scrolls or
/// drags, as Slint has it.
const SLACK: f32 = 10.;
/// How long a finger rests until it is held.
pub(crate) const HOLD: Duration = Duration::from_millis(500);
/// How long it takes until a finger near the cursor has that.
const PICK_UP: Duration = Duration::from_millis(75);
/// How long it takes until one near what is being composed has the cursor in that, unless it goes on
/// before.
const PICK_UP_COMPOSED: Duration = Duration::from_millis(330);
/// How long a text waits for the second tap of a double tap.
const SECOND_TAP: Duration = Duration::from_millis(450);
/// UIKit can act on a finger before that is known here. It puts the menu away when one lands beside
/// it.
const JUST_BEFORE: Duration = Duration::from_millis(100);
/// How long the menu waits after a finger at the cursor. Another tap could follow, and select the
/// word.
pub(crate) const AT_CURSOR: Duration = Duration::from_millis(250);

/// How far down a finger goes ahead of what it drags, so that the line of that shows above it.
const AHEAD: f64 = 40.;

/// Whether a finger is near enough to the cursor to take that along. The way from the finger to the
/// middle of the cursor is in UIKit's points.
pub(crate) fn reaches_cursor((right, down): (f64, f64)) -> bool {
    right.hypot(down) <= 39. && (-30. ..=22.).contains(&down)
}

/// Whether a finger is near enough to what is being composed to move the cursor in that. The way is
/// that from the finger to the middle of the cursor at the nearest place there, which is so high.
/// WebKit has the same distance:
/// <https://github.com/WebKit/WebKit/blob/main/Source/WebKit/WebProcess/WebPage/Cocoa/PositionInformationForWebPage.mm>
pub(crate) fn reaches_composition((right, down): (f64, f64), height: f64) -> bool {
    right.abs() <= 66. && down.abs() + height / 2. <= 66.
}

/// How far down a finger drags something. `down` is where that would be if it went along with the
/// finger all the way. It stays at the lower `edge` of its line first, until the finger is [`AHEAD`]
/// of it, and from then on both go down and up together. Android's handles do so too:
/// <https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/widget/Editor.java>
pub(crate) fn drags_to(down: f64, ahead: &mut f64, edge: f64) -> f64 {
    *ahead = ahead.max((down - edge).min(AHEAD));
    down - *ahead
}

/// What is selected in the text input that has the focus. `T` tells the inputs apart.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Selected<T> {
    pub(crate) input: T,
    pub(crate) range: Range<usize>,
}

/// What a finger comes down near to, and soon has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Near {
    Cursor,
    /// What is being composed. The cursor goes to the finger there.
    Composition,
}

/// What a finger does to the menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Menu {
    Leave,
    Hide,
    Show { after: Duration },
}

#[derive(Clone)]
pub(crate) struct Finger<T> {
    pub(crate) id: i32,
    pub(crate) landed: Instant,
    pub(crate) start: (f32, f32),
    pub(crate) at: (f32, f32),
    /// What was selected when it came down.
    pub(crate) before: Option<Selected<T>>,
    menu_was_open: bool,
    /// Whether the menu was still to come.
    menu_was_due: bool,
    is_second_tap: bool,
    pub(crate) near: Option<Near>,
    /// Whether it got the cursor for that.
    picked_up: bool,
    on_text: bool,
    has_moved: bool,
    /// Whether the text knows that it is held.
    holds: bool,
    /// Whether the text has brought the cursor to it then.
    has_brought: bool,
}

impl<T> Finger<T> {
    fn is_held(&self, now: Instant) -> bool {
        !self.has_moved && now - self.landed >= HOLD
    }

    /// When it has the cursor, if it came down near enough.
    fn picks_up_at(&self) -> Option<Instant> {
        let rests = match self.near? {
            // Something that scrolls may still hold it back from the text.
            Near::Composition if self.has_moved => Duration::ZERO,
            _ if !self.on_text => return None,
            Near::Composition => PICK_UP_COMPOSED,
            Near::Cursor => PICK_UP,
        };
        Some(self.landed + rests)
    }

    fn has_cursor(&self, now: Instant) -> bool {
        self.picks_up_at().is_some_and(|then| now >= then)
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
        near: Option<Near>,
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
            near: near.filter(|near| *near == Near::Composition || !is_second_tap),
            picked_up: false,
            on_text: false,
            has_moved: false,
            holds: false,
            has_brought: false,
        });
    }

    /// The finger has pressed the text, rather than scrolled it or pressed something else. The text
    /// says so again once it has brought the cursor to a finger that is held.
    pub(crate) fn presses_text(&mut self) {
        if let Some(finger) = &mut self.finger {
            finger.on_text = true;
            finger.has_brought = finger.holds;
        }
    }

    /// When the finger that is down has the cursor, unless it already does.
    pub(crate) fn picks_up_at(&self) -> Option<Instant> {
        self.finger.as_ref().filter(|finger| !finger.picked_up)?.picks_up_at()
    }

    /// The finger that has the cursor now. Says so once.
    pub(crate) fn picks_up_cursor(&mut self, now: Instant) -> Option<&Finger<T>> {
        let finger = self.finger.as_mut().filter(|finger| finger.has_cursor(now))?;
        (!std::mem::replace(&mut finger.picked_up, true)).then_some(finger)
    }

    /// Whether a finger came down near what is being composed.
    pub(crate) fn is_near_composition(&self, id: i32) -> bool {
        self.finger(id).is_some_and(|finger| finger.near == Some(Near::Composition))
    }

    pub(crate) fn moves(&mut self, id: i32, at: (f32, f32)) -> Menu {
        let Some(finger) = self.finger.as_mut().filter(|finger| finger.id == id) else {
            return Menu::Leave;
        };
        finger.at = at;
        if finger.has_moved || near(at, finger.start) {
            return Menu::Leave;
        }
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

    /// The finger that is held on the text, once the cursor has come to it.
    pub(crate) fn held(&self) -> Option<&Finger<T>> {
        self.finger.as_ref().filter(|finger| finger.has_brought)
    }

    fn finger(&self, id: i32) -> Option<&Finger<T>> {
        self.finger.as_ref().filter(|finger| finger.id == id)
    }

    /// Whether a finger that has just come down goes on with the tap before.
    pub(crate) fn taps_twice(&self, id: i32) -> bool {
        self.finger(id).is_some_and(|finger| finger.is_second_tap)
    }

    /// Whether a finger goes on from the second of two taps on the text, which selects along with it.
    pub(crate) fn selects_along(&self, id: i32) -> bool {
        self.finger(id).is_some_and(|finger| finger.is_second_tap && finger.on_text)
    }

    /// Whether a finger that lifts now has tapped, on the text or on something else.
    pub(crate) fn taps(&self, id: i32, now: Instant) -> bool {
        self.finger(id).is_some_and(|finger| !finger.has_moved && !finger.is_held(now))
    }

    /// Whether the finger that lifts now has tapped the text.
    pub(crate) fn taps_text(&self, id: i32, now: Instant) -> bool {
        self.taps(id, now) && self.finger(id).is_some_and(|finger| finger.on_text)
    }

    /// Whether the finger that lifts now has tapped the text at the cursor, which stays there.
    pub(crate) fn taps_cursor(&self, id: i32, now: Instant) -> bool {
        self.taps(id, now) && self.finger(id).is_some_and(|finger| finger.has_cursor(now))
    }

    /// The finger lifts, and the text has done with it what it does.
    pub(crate) fn lifts(&mut self, id: i32, now: Instant, after: Option<Selected<T>>) -> Menu {
        let Some(finger) = self.finger.take_if(|finger| finger.id == id) else {
            return Menu::Leave;
        };
        let is_held = finger.is_held(now);
        let at_cursor = is_held || finger.has_cursor(now);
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
            true if finger.menu_was_open && !(range.is_empty() && at_cursor) => Menu::Hide,
            true if range.is_empty() => Menu::Show { after: AT_CURSOR },
            true => Menu::Show { after: Duration::ZERO },
        }
    }

    /// The system takes the touch for something else.
    pub(crate) fn is_cancelled(&mut self, id: i32) {
        self.finger.take_if(|finger| finger.id == id);
    }
}
