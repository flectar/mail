// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! The menu that iOS offers at a text, with Cut, Copy and Paste:
//! <https://developer.apple.com/documentation/uikit/uieditmenuinteraction>
//!
//! UIKit asks the view of the text for what can be done, and does it through that. When the menu
//! comes and goes is decided here, by the rules in [`super::touches`].

use objc2::sel;
use objc2_foundation::ns_string;
use objc2_ui_kit::{UICommand, UIPasteboard};

use super::*;

/// How often to look whether a text that still moves has come to rest.
const WHILE_IT_MOVES: Duration = Duration::from_millis(100);

impl TextInputView {
    /// What is selected, or where the cursor is. While something is being composed that is the
    /// keyboard's, and there is no menu for it.
    pub(super) fn selected(&self) -> Option<Selected<ItemWeak>> {
        self.read_text_input();
        let range = self.document().selection();
        (!self.is_composing()).then(|| Selected { input: self.ivars().client.clone(), range })
    }

    /// Moves the cursor from where a tap has put it to the edge of a word, as UIKit's own text
    /// fields do. In a word that is the end, or the start right behind the first letter. Between
    /// words it is the start of the next one. WebKit's `wordBoundaryForPositionWithoutCrossingLine`
    /// goes by the same rule:
    /// <https://github.com/WebKit/WebKit/blob/main/Source/WebCore/editing/VisibleUnits.cpp>
    ///
    /// Behind the last word of a line UIKit goes on to a line further down. This goes to the end of
    /// the one that was tapped.
    pub(super) fn go_beside_word(&self) {
        self.read_text_input();
        let document = self.document();
        let at = document.cursor;
        if document.anchor != at {
            return;
        }
        // One word, whatever is in it.
        if self.is_password() {
            let to = if 2 * at > document.len() { document.len() } else { 0 };
            return self.change(false, || self.select(to..to));
        }
        let cursor = self.cursor_rect();
        let Some(line) = self.line_through(middle(cursor)).filter(|line| at < line.end) else {
            return;
        };
        let around = self.word_at(at, UITextStorageDirection::Backward);
        let to = match around.filter(|word| at < word.end) {
            Some(word) if at <= document.letters_from(word.start, 1) => word.start,
            Some(word) => word.end,
            None => std::iter::successors(Some(at), |at| Some(document.letters_from(*at, 1)))
                .take_while(|at| *at < line.end)
                .find(|at| self.word_at(*at, UITextStorageDirection::Forward).is_some())
                .unwrap_or_else(|| self.within_line(line.end, cursor)),
        };
        // Where a line goes on in the next one without a space, such a place is in both, and the
        // cursor could show in the other one.
        let is_here = |beside| is_same_line(self.caret(to, beside), cursor);
        let after_space = document.text_before(to).ends_with(char::is_whitespace);
        if is_here(TextCursorAffinity::NextCharacter)
            && (after_space || is_here(TextCursorAffinity::PreviousCharacter))
        {
            self.change(false, || self.select(to..to));
        }
    }

    /// Moves the cursor to a finger, as far as what is being composed goes. That stays, and the
    /// keyboard goes on with it from there. WebKit's `GestureType::PhraseBoundary` does so too:
    /// <https://github.com/WebKit/WebKit/blob/main/Source/WebKit/WebProcess/WebPage/Cocoa/WebPageCocoa.mm>
    pub(super) fn go_within_composition(&self, finger: LogicalPoint) {
        if let Some(to) = self.place_in_composition(self.point(finger)) {
            self.change(false, || self.select(to..to));
        }
    }

    /// Puts the cursor back where it was, in the line that it showed in.
    pub(super) fn go_back(&self, offset: usize, line: NSRect) {
        self.read_text_input();
        if self.document().cursor != offset || !is_same_line(self.cursor_rect(), line) {
            let to = self.within_line(offset, line);
            self.change(false, || self.select(to..to));
        }
    }

    /// The word that a place is in. One that ends there is backward, one that begins there forward.
    fn word_at(&self, offset: usize, direction: UITextStorageDirection) -> Option<Range<usize>> {
        let position = TextPosition::at(offset, self.mtm());
        let tokenizer = self.ivars().tokenizer.get_or_init(|| Tokenizer::new(self));
        let tokenizer: &ProtocolObject<dyn UITextInputTokenizer> =
            ProtocolObject::from_ref(&**tokenizer);
        let word = tokenizer.rangeEnclosingPosition_withGranularity_inDirection(
            &position,
            UITextGranularity::Word,
            direction.0,
        )?;
        offsets_of(&word).filter(|word| !word.is_empty())
    }

    /// The part of the selection, or of the cursor, that shows.
    fn menu_target(&self) -> Option<NSRect> {
        let clip = self.visible_part()?;
        let (left, top) = (clip.origin.x, clip.origin.y);
        let (right, bottom) = (left + clip.size.width, top + clip.size.height);
        let selection = self.document().selection();
        let [start, end] = match selection.is_empty() {
            true => [self.cursor_rect(); 2],
            false => [
                self.caret(selection.start, TextCursorAffinity::NextCharacter),
                self.caret(selection.end, TextCursorAffinity::PreviousCharacter),
            ],
        };
        // More than one line goes from side to side.
        let is_line = start.origin.y == end.origin.y;
        let (x, to_x) = match is_line {
            true => (start.origin.x.min(end.origin.x), start.origin.x.max(end.origin.x)),
            false => (left, right),
        };
        let (x, to_x) = (x.max(left), to_x.min(right));
        let y = start.origin.y.max(top);
        let to_y = (end.origin.y + end.size.height).min(bottom);
        (x <= to_x && y < to_y)
            .then(|| NSRect::new(NSPoint::new(x, y), NSSize::new((to_x - x).max(1.), to_y - y)))
    }

    /// The part that shows, and how far up the window the keyboard is.
    fn menu_place(&self) -> Option<(NSRect, f32)> {
        let keyboard = self.with_text_input(|_, _, adapter| {
            adapter.window().virtual_keyboard(i_slint_core::InternalToken)
        })?;
        self.menu_target().map(|target| (target, keyboard.map_or(f32::MAX, |(at, _)| at.y)))
    }

    /// Shows the menu after a while, once the text and the keyboard rest.
    pub(super) fn show_menu_in(&self, delay: Duration) {
        let place = self.menu_place();
        self.ivars().menu_of_text.borrow_mut().is_asked_for(place);
        self.look_in(delay.max(WHILE_IT_MOVES));
    }

    /// A finger has come down on the text, and the menu isn't to come under that. Says whether it
    /// was still to come.
    pub(super) fn take_menu_back(&self) -> bool {
        self.ivars().menu_due.stop();
        self.ivars().menu_of_text.borrow_mut().is_taken_back()
    }

    /// Looks after a while where the text is by then.
    fn look_in(&self, delay: Duration) {
        let this = WeakId::new(self);
        self.ivars().menu_due.start(TimerMode::SingleShot, delay, move || {
            let Some(this) = this.load() else { return };
            let place = this.menu_place();
            let step = this.ivars().menu_of_text.borrow_mut().looks(place);
            this.step(step);
        });
    }

    fn step(&self, step: Step) {
        match step {
            Step::Leave => {}
            Step::LookAgain => self.look_in(WHILE_IT_MOVES),
            Step::Show => self.show_menu(),
            Step::Move => self.menu().updateVisibleMenuPositionAnimated(false),
            Step::Dismiss => self.menu().dismissMenu(),
        }
    }

    fn show_menu(&self) {
        let target = self.shown_menu_target();
        let middle = NSPoint::new(
            target.origin.x + target.size.width / 2.,
            target.origin.y + target.size.height / 2.,
        );
        let configuration = unsafe {
            UIEditMenuConfiguration::configurationWithIdentifier_sourcePoint(
                None,
                middle,
                self.mtm(),
            )
        };
        self.menu().presentEditMenuWithConfiguration(&configuration);
    }

    /// Says whether the menu was open, or had just been shown.
    pub(super) fn hide_menu(&self) -> bool {
        self.ivars().menu_due.stop();
        let was_open = self.ivars().menu_of_text.borrow_mut().has_to_go();
        if was_open {
            self.menu().dismissMenu();
        }
        was_open
    }

    fn menu(&self) -> &UIEditMenuInteraction {
        self.ivars().menu.get_or_init(|| {
            let delegate = ProtocolObject::from_ref(self);
            let menu = UIEditMenuInteraction::initWithDelegate(
                UIEditMenuInteraction::alloc(self.mtm()),
                Some(delegate),
            );
            self.addInteraction(ProtocolObject::from_ref(&*menu));
            menu
        })
    }

    /// UIKit's menu with an entry behind Paste that leaves the formatting out. UIKit has the
    /// action for it and gives it a title, but offers it only in a menu that asks for it. None is
    /// UIKit's menu as it is, for a text without formatting or while there is none to paste.
    pub(super) fn menu_with_plain_paste(
        &self,
        suggested: &NSArray<UIMenuElement>,
    ) -> Option<Retained<UIMenu>> {
        let formatted = NSArray::from_slice(&[ns_string!("public.html")]);
        if !self.pastes_formatting()
            || !UIPasteboard::generalPasteboard().containsPasteboardTypes(&formatted)
        {
            return None;
        }
        let is_paste = |entry: &Retained<UIMenuElement>| {
            let command = entry.downcast_ref::<UICommand>();
            command.is_some_and(|command| unsafe { command.action() } == sel!(paste:))
        };
        let plain = unsafe {
            UICommand::commandWithTitle_image_action_propertyList(
                ns_string!("Paste and Match Style"),
                None,
                sel!(pasteAndMatchStyle:),
                None,
                self.mtm(),
            )
        };
        let mut groups = suggested.to_vec();
        groups.iter_mut().find_map(|group| {
            let menu = group.downcast_ref::<UIMenu>()?;
            let mut entries = menu.children().to_vec();
            let paste = entries.iter().position(is_paste)?;
            entries.insert(paste + 1, plain.clone().into_super());
            let menu = menu.menuByReplacingChildren(&NSArray::from_retained_slice(&entries));
            *group = menu.into_super();
            Some(())
        })?;
        Some(UIMenu::menuWithChildren(&NSArray::from_retained_slice(&groups), self.mtm()))
    }

    /// Keeps the menu at the text, as long as that is in sight.
    pub(super) fn follow_menu(&self) {
        if !self.ivars().menu_of_text.borrow().is_wanted() {
            return;
        }
        let looks_soon = self.ivars().menu_due.running();
        let place = self.menu_place();
        let step = self.ivars().menu_of_text.borrow_mut().follows(place, looks_soon);
        self.step(step);
    }

    /// Where the menu points to.
    pub(super) fn shown_menu_target(&self) -> NSRect {
        let last = self.ivars().menu_of_text.borrow().place;
        self.menu_target().or(last.map(|(target, _)| target)).unwrap_or(NSRect::ZERO)
    }

    pub(super) fn menu_comes(&self) {
        let place = self.menu_place();
        self.ivars().menu_of_text.borrow_mut().comes(place);
        self.ivars().touches.borrow_mut().menu_came();
    }

    pub(super) fn menu_goes(&self) {
        self.ivars().menu_of_text.borrow_mut().goes();
        self.ivars().touches.borrow_mut().menu_goes(Instant::now());
    }

    pub(super) fn is_password(&self) -> bool {
        self.ivars().input_type.get() == InputType::Password
    }

    fn pastes_formatting(&self) -> bool {
        self.with_text_input(|input, _, _| input.pastes_formatting()) == Some(true)
    }

    /// Whether the text input can do now what a menu or a hardware keyboard may ask for, if that
    /// is one of its actions.
    pub(super) fn can_perform(&self, action: Sel) -> Option<bool> {
        let document = self.document();
        let selection = document.selection();
        let clipboard = UIPasteboard::generalPasteboard;
        let can = if action == sel!(cut:) || action == sel!(copy:) {
            !selection.is_empty() && !self.is_password()
        } else if action == sel!(paste:) {
            // These ask only what kind of content there is, which the user isn't told of.
            unsafe {
                clipboard().hasStrings() || (self.pastes_formatting() && clipboard().hasImages())
            }
        } else if action == sel!(pasteAndMatchStyle:) {
            self.pastes_formatting() && unsafe { clipboard().hasStrings() }
        } else if action == sel!(select:) {
            selection.is_empty() && document.len() > 0 && !self.is_password()
        } else if action == sel!(selectAll:) {
            selection.len() < document.len()
        } else {
            return None;
        };
        Some(can && self.with_text_input(|_, _, _| ()).is_some())
    }

    /// Selects the word at the cursor, and offers what can be done with that.
    pub(super) fn select_word(&self) {
        let cursor = self.document().cursor;
        let before = self.document().text_before(cursor).trim_end().encode_utf16().count();
        let word = [
            (cursor, UITextStorageDirection::Backward),
            (cursor, UITextStorageDirection::Forward),
            (before, UITextStorageDirection::Backward),
        ]
        .into_iter()
        .find_map(|(at, direction)| self.word_at(at, direction));
        if let Some(word) = word {
            self.change(false, || self.select(word));
            self.show_menu_in(Duration::ZERO);
        }
    }

    pub(super) fn select_everything(&self) {
        // The menu goes for this, while a hardware keyboard selects without one.
        let with_menu = self.ivars().touches.borrow().menu_just_went(Instant::now());
        self.press_with_control("a", false);
        if with_menu {
            self.show_menu_in(Duration::ZERO);
        }
    }

    /// Presses a key together with Control, which stands for Command. The text input or the
    /// application does with it what it does for a hardware keyboard. For Paste that is to read
    /// the clipboard at once, which iOS leaves to an app without asking the user only while the
    /// menu has it paste: <https://developer.apple.com/documentation/uikit/uipasteboard>
    pub(super) fn press_with_control(&self, letter: &str, shift: bool) {
        self.change(matches!(letter, "x" | "v"), || {
            // Else the selection, or what is pasted, would replace a text being composed.
            self.commit_marked(&self.document());
            self.read_text_input();
            let modifiers =
                [Some(key_codes::Control), shift.then_some(key_codes::Shift)].into_iter().flatten();
            let modifiers: Vec<String> = modifiers.map(|key| key.to_string()).collect();
            for modifier in &modifiers {
                self.key(modifier, KeyEventType::KeyPressed);
            }
            self.press(letter);
            for modifier in modifiers.iter().rev() {
                self.key(modifier, KeyEventType::KeyReleased);
            }
        });
    }
}
