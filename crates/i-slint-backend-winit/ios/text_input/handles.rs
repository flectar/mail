// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! The handles at the ends of a selection and the loupe over the text at a finger.
//!
//! UIKit draws both, and asks the view of the text where the selection is:
//! <https://developer.apple.com/documentation/uikit/adopting-system-selection-ui-in-custom-text-views>
//! Slint itself draws the cursor and the selection, and the window has the touches, so what a
//! finger does to a handle or to the cursor is decided here.

use std::cmp::Ordering;

use objc2_ui_kit::{
    UIColor, UICoordinateSpace, UITextLoupeSession, UITextSelectionDisplayInteraction,
    UITextSelectionHighlightView,
};

use super::*;

/// How far from a handle a finger still takes it, which makes that as large as Apple asks for:
/// <https://developer.apple.com/design/human-interface-guidelines/accessibility>
const REACH: f64 = 22.;
/// From the line to the middle of the round end of a handle.
const TO_KNOB: f64 = 6.;
/// How long UIKit waits after a selection was dragged, as it was seen on iOS 26.5 and 27.2.
const MENU_AFTER_DRAG: Duration = Duration::from_millis(230);

struct SelectionRectIvars {
    rect: NSRect,
    is_rtl: bool,
    has_start: bool,
    has_end: bool,
}

define_class!(
    #[unsafe(super = UITextSelectionRect)]
    #[thread_kind = MainThreadOnly]
    #[name = "SlintTextSelectionRect"]
    #[ivars = SelectionRectIvars]
    struct SelectionRect;

    impl SelectionRect {
        #[unsafe(method(rect))]
        fn rect(&self) -> NSRect {
            self.ivars().rect
        }

        #[unsafe(method(writingDirection))]
        fn writing_direction(&self) -> NSWritingDirection {
            match self.ivars().is_rtl {
                true => NSWritingDirection::RightToLeft,
                false => NSWritingDirection::LeftToRight,
            }
        }

        #[unsafe(method(containsStart))]
        fn contains_start(&self) -> bool {
            self.ivars().has_start
        }

        #[unsafe(method(containsEnd))]
        fn contains_end(&self) -> bool {
            self.ivars().has_end
        }

        #[unsafe(method(isVertical))]
        fn is_vertical(&self) -> bool {
            false
        }
    }
);

define_class!(
    /// In place of UIKit's own selection, as Slint draws that.
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[name = "SlintTextUndrawnView"]
    struct Undrawn;

    unsafe impl UITextSelectionHighlightView for Undrawn {
        #[unsafe(method_id(selectionRects))]
        fn selection_rects(&self) -> Retained<NSArray<UITextSelectionRect>> {
            NSArray::new()
        }

        #[unsafe(method(setSelectionRects:))]
        fn set_selection_rects(&self, _rects: &NSArray<UITextSelectionRect>) {}
    }
);

// As every view does.
unsafe impl NSObjectProtocol for Undrawn {}
unsafe impl UICoordinateSpace for Undrawn {}

impl Undrawn {
    fn view(mtm: MainThreadMarker) -> Retained<UIView> {
        let this = Self::alloc(mtm).set_ivars(());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        this.into_super()
    }
}

/// The ends of a selection, each with the line it is in and whether that shows.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Ends {
    start: (NSRect, bool),
    end: (NSRect, bool),
}

/// A finger that has a handle or the cursor.
pub(super) struct Grip {
    /// The text input that it has them of.
    pub(super) client: ItemWeak,
    pub(super) finger: i32,
    pub(super) landed: (LogicalPoint, Instant),
    of: Gripped,
    /// From where the finger came down to the middle of the line.
    to_line: (f64, f64),
    /// How far down the finger has gone ahead since.
    ahead: f64,
    pub(super) drags: bool,
    /// Whether the window has the finger as well, which may still tap the text at the cursor.
    pub(super) in_window: bool,
}

enum Gripped {
    Handle {
        is_start: bool,
        /// The end of the selection that stays where it is.
        other_end: usize,
    },
    Cursor {
        /// Where it was before the finger came down, if it was in this text.
        from: Option<usize>,
    },
    /// The cursor in what is being composed.
    Composition,
}

impl Grip {
    /// Whether the finger drags once it is at a place, rather than only trembles.
    pub(super) fn goes_to(&mut self, at: LogicalPoint) -> bool {
        let trembles = match self.of {
            Gripped::Handle { .. } => 4.,
            Gripped::Cursor { .. } => 7.,
            Gripped::Composition => 0.,
        };
        self.drags |= (at - self.landed.0).length() > trembles;
        self.drags
    }
}

/// The way from a point to the middle of a line.
fn way_to(line: NSRect, from: NSPoint) -> (f64, f64) {
    (line.origin.x - from.x, middle(line) - from.y)
}

impl TextInputView {
    /// What a range covers, line by line. All UIKit does with it is to place the handles.
    pub(super) fn selection_rects(
        &self,
        range: Range<usize>,
    ) -> Retained<NSArray<UITextSelectionRect>> {
        if range.is_empty() {
            return NSArray::new();
        }
        let start = self.caret(range.start, TextCursorAffinity::NextCharacter);
        let end = self.caret(range.end, TextCursorAffinity::PreviousCharacter);
        let rect = |x: f64, to_x: f64, y: f64, to_y: f64, is_rtl, has_start, has_end| {
            let rect =
                NSRect::new(NSPoint::new(x.min(to_x), y), NSSize::new((to_x - x).abs(), to_y - y));
            let ivars = SelectionRectIvars { rect, is_rtl, has_start, has_end };
            let this = SelectionRect::alloc(self.mtm()).set_ivars(ivars);
            let this: Retained<SelectionRect> = unsafe { msg_send![super(this), init] };
            this.into_super()
        };
        let bottom = |line: NSRect| line.origin.y + line.size.height;
        if start.origin.y == end.origin.y {
            let is_rtl = end.origin.x < start.origin.x;
            return NSArray::from_retained_slice(&[rect(
                start.origin.x,
                end.origin.x,
                start.origin.y,
                bottom(start),
                is_rtl,
                true,
                true,
            )]);
        }
        let (left, right) = (0., self.bounds().size.width);
        let last_letter = self.document().letters_from(range.end, -1);
        let (start_rtl, end_rtl) = (self.is_rtl_at(range.start), self.is_rtl_at(last_letter));
        let mut rects = vec![rect(
            start.origin.x,
            if start_rtl { left } else { right },
            start.origin.y,
            bottom(start),
            start_rtl,
            true,
            false,
        )];
        if bottom(start) < end.origin.y {
            rects.push(rect(left, right, bottom(start), end.origin.y, end_rtl, false, false));
        }
        rects.push(rect(
            if end_rtl { right } else { left },
            end.origin.x,
            end.origin.y,
            bottom(end),
            end_rtl,
            false,
            true,
        ));
        NSArray::from_retained_slice(&rects)
    }

    fn handles(&self) -> &UITextSelectionDisplayInteraction {
        self.ivars().handles.get_or_init(|| {
            let handles = UITextSelectionDisplayInteraction::initWithTextInput_delegate(
                UITextSelectionDisplayInteraction::alloc(self.mtm()),
                ProtocolObject::from_ref(self),
                ProtocolObject::from_ref(self),
            );
            self.addInteraction(ProtocolObject::from_ref(&*handles));
            // Slint draws the cursor too, but the loupe only grows out of UIKit's own and shrinks
            // into that. With nothing in its mask it doesn't show, whatever UIKit does to it.
            handles.cursorView().setMaskView(Some(&UIView::new(self.mtm())));
            unsafe { handles.setHighlightView(&Undrawn::view(self.mtm())) };
            handles.setActivated(self.isFirstResponder());
            handles
        })
    }

    /// Has the handles show as long as the view has the keyboard. Apple asks for that, and UIKit's
    /// own fields do it too where another application takes the keyboard.
    pub(super) fn turn_handles(&self) {
        if let Some(handles) = self.ivars().handles.get() {
            handles.setActivated(self.isFirstResponder());
            self.place_handles();
        }
    }

    /// Has the handles take the color that the view has now. UIKit dims that while a page lies over
    /// the application, and gives the keyboard back before the page has gone. WebKit turns its own
    /// handles off and on for this as well:
    /// <https://github.com/WebKit/WebKit/blob/main/Source/WebKit/UIProcess/ios/WKContentViewInteraction.mm>
    pub(super) fn refresh_handles(&self) {
        if let Some(handles) = self.ivars().handles.get() {
            handles.setActivated(false);
        }
        self.turn_handles();
    }

    /// Has UIKit put its unseen cursor and the handles where they are in the text now, without those
    /// that are scrolled away.
    fn place_handles(&self) {
        let handles = self.handles();
        if !handles.isActivated() {
            return;
        }
        handles.setNeedsSelectionUpdate();
        handles.layoutManagedSubviews();
        if let Some(ends) = self.ivars().ends.get() {
            let handles = handles.handleViews().to_vec();
            for (handle, shows) in handles.iter().zip([ends.start.1, ends.end.1]) {
                handle.setHidden(!shows);
            }
        }
    }

    /// Whether a line shows, rather than being scrolled away.
    fn shows(&self, line: NSRect) -> bool {
        self.visible_part().is_some_and(|clip| {
            (clip.origin.y..=clip.origin.y + clip.size.height).contains(&middle(line))
                && (clip.origin.x - 1.0..=clip.origin.x + clip.size.width + 1.0)
                    .contains(&line.origin.x)
        })
    }

    /// Keeps the handles and the loupe at the text.
    pub(super) fn follow_selection(&self) {
        let selection = self.document().selection();
        let ends = (!selection.is_empty() && !self.is_composing()).then(|| {
            let end = |at, beside| {
                let line = self.caret(at, beside);
                (line, self.shows(line))
            };
            Ends {
                start: end(selection.start, TextCursorAffinity::NextCharacter),
                end: end(selection.end, TextCursorAffinity::PreviousCharacter),
            }
        });
        let last = self.ivars().ends.replace(ends);
        if ends != last {
            if last.is_none() {
                self.color_handles();
            }
            self.place_handles();
        }
        // A finger at rest can have the loupe as the other hand begins to compose something.
        match self.is_composing() {
            true => self.hide_loupe(),
            false => self.follow_finger(),
        }
    }

    /// The handles have the color of the cursor.
    fn color_handles(&self) {
        let color = self.with_text_input(|input, _, _| input.selection_background_color());
        if let Some(color) = color.map(|color| color.to_argb_u8()) {
            let [red, green, blue] =
                [color.red, color.green, color.blue].map(|part| f64::from(part) / 255.);
            let color = UIColor::colorWithRed_green_blue_alpha(red, green, blue, 1.);
            unsafe { self.setTintColor(Some(&color)) };
        }
    }

    /// The handle that a finger came down on.
    pub(super) fn grip(&self, finger: i32, landed: (LogicalPoint, Instant)) -> Option<Grip> {
        let ends = self.ivars().ends.get().filter(|_| self.isFirstResponder())?;
        let NSPoint { x, y } = self.point(landed.0);
        let distance = |(line, shows): (NSRect, bool), is_start: bool| {
            let (top, bottom) = match is_start {
                true => (line.origin.y - TO_KNOB, middle(line)),
                false => (middle(line), line.origin.y + line.size.height + TO_KNOB),
            };
            let distance = (line.origin.x - x).hypot(y.clamp(top, bottom) - y);
            (shows && distance <= REACH).then_some(distance)
        };
        let (start, end) = (distance(ends.start, true), distance(ends.end, false));
        let is_start = match (start, end) {
            (None, None) => return None,
            (Some(start), Some(end)) => start < end,
            (start, _) => start.is_some(),
        };
        let line = if is_start { ends.start.0 } else { ends.end.0 };
        let selection = self.document().selection();
        let other_end = if is_start { selection.end } else { selection.start };
        Some(Grip {
            client: self.ivars().client.clone(),
            finger,
            landed,
            of: Gripped::Handle { is_start, other_end },
            to_line: way_to(line, NSPoint { x, y }),
            ahead: 0.,
            drags: false,
            in_window: false,
        })
    }

    /// What a finger that comes down on the text is near enough to.
    pub(super) fn near(&self, finger: LogicalPoint) -> Option<Near> {
        // It can be on another text beside this one.
        let is_here = self.with_text_input(|input, item, _| {
            let origin = item.map_to_native_window(item.geometry().origin);
            let area = LogicalRect::new(origin, item.geometry().size);
            input.is_drawn_elsewhere() || area.contains(finger)
        });
        let finger = self.point(finger);
        let shows = self.visible_part().is_some_and(|part| {
            let (right, down) = (finger.x - part.origin.x, finger.y - part.origin.y);
            (0.0..=part.size.width).contains(&right) && (0.0..=part.size.height).contains(&down)
        });
        if is_here != Some(true) || !shows || !self.isFirstResponder() {
            return None;
        }
        if self.is_composing() {
            let place = self.place_in_composition(finger)?;
            let cursor = self.caret(place, TextCursorAffinity::NextCharacter);
            return reaches_composition(way_to(cursor, finger), cursor.size.height)
                .then_some(Near::Composition);
        }
        let cursor = self.cursor_rect();
        let is_near = self.document().selection().is_empty()
            && self.shows(cursor)
            && reaches_cursor(way_to(cursor, finger));
        is_near.then_some(Near::Cursor)
    }

    /// The place in what is being composed that is closest to a finger.
    pub(super) fn place_in_composition(&self, finger: NSPoint) -> Option<usize> {
        let marked = self.document().marked.clone()?;
        // Above the text it is one in the first line.
        let top = middle(self.caret(0, TextCursorAffinity::NextCharacter));
        let at = self.offset_at(NSPoint::new(finger.x, finger.y.max(top)))?;
        Some(at.clamp(marked.start, marked.end))
    }

    /// Has a finger at a place take the cursor along that was somewhere before, and shows that in the
    /// loupe.
    pub(super) fn grip_cursor(
        &self,
        finger: i32,
        landed: (LogicalPoint, Instant),
        from: Option<usize>,
    ) -> Grip {
        self.hide_menu();
        let at = self.point(landed.0);
        self.show_loupe(at, Some(&self.handles().cursorView()));
        Grip {
            client: self.ivars().client.clone(),
            finger,
            landed,
            of: Gripped::Cursor { from },
            to_line: way_to(self.cursor_rect(), at),
            ahead: 0.,
            drags: false,
            in_window: true,
        }
    }

    /// Has a finger move the cursor in what is being composed.
    pub(super) fn grip_composition(&self, finger: i32, landed: (LogicalPoint, Instant)) -> Grip {
        Grip {
            client: self.ivars().client.clone(),
            finger,
            landed,
            of: Gripped::Composition,
            to_line: (0., 0.),
            ahead: 0.,
            drags: true,
            in_window: true,
        }
    }

    /// How long the menu waits after a finger with a handle or the cursor has lifted. It only comes
    /// for the cursor if that is back in its place.
    pub(super) fn menu_after(&self, grip: &Grip) -> Option<Duration> {
        match grip.of {
            _ if !self.still_has(grip) => None,
            Gripped::Handle { .. } => Some(MENU_AFTER_DRAG),
            Gripped::Cursor { from } => {
                from.filter(|&from| self.document().selection() == (from..from)).map(|_| AT_CURSOR)
            }
            Gripped::Composition => None,
        }
    }

    /// The line of what a finger has.
    fn line_of(&self, grip: &Grip) -> NSRect {
        let selection = self.document().selection();
        match grip.of {
            Gripped::Cursor { .. } | Gripped::Composition => self.cursor_rect(),
            Gripped::Handle { other_end, .. } if selection.start == other_end => {
                self.caret(selection.end, TextCursorAffinity::PreviousCharacter)
            }
            Gripped::Handle { .. } => {
                self.caret(selection.start, TextCursorAffinity::NextCharacter)
            }
        }
    }

    /// Whether what a finger has is still there. The other hand can have typed over the selection,
    /// or have begun to compose something, or ended that.
    fn still_has(&self, grip: &Grip) -> bool {
        match grip.of {
            Gripped::Handle { .. } => {
                !self.is_composing() && !self.document().selection().is_empty()
            }
            Gripped::Cursor { .. } => !self.is_composing(),
            Gripped::Composition => self.is_composing(),
        }
    }

    /// Takes the end of the selection or the cursor along with the finger that has it.
    pub(super) fn drag(&self, grip: &mut Grip, finger: LogicalPoint) {
        if !self.still_has(grip) {
            return self.hide_loupe();
        }
        self.hide_menu();
        let finger = self.point(finger);
        let line = self.line_of(grip);
        // The next line begins at the edge itself.
        let edge = line.origin.y + line.size.height - 1.;
        let (right, down) = grip.to_line;
        let mut at =
            NSPoint::new(finger.x + right, drags_to(finger.y + down, &mut grip.ahead, edge));
        let mut within = |top: f64, bottom: f64| at.y = at.y.max(top).min(bottom.max(top));
        // One line beyond what shows has the text scroll by that.
        if let Some(clip) = self.visible_part() {
            within(clip.origin.y - 1., clip.origin.y + clip.size.height + 1.);
        }
        // Above the first line it stays in that, and so it does below the last one.
        let first = self.caret(0, TextCursorAffinity::NextCharacter);
        let last = self.caret(self.document().len(), TextCursorAffinity::PreviousCharacter);
        within(middle(first), middle(last));
        match grip.of {
            Gripped::Handle { is_start, other_end } => {
                let Some(to) = self.offset_at(at) else { return };
                let document = self.document();
                if to != other_end && (document.anchor, document.cursor) != (other_end, to) {
                    self.begin_drag();
                    self.select_between(other_end, to);
                }
                let handles = self.handles().handleViews().to_vec();
                let handle = handles.get(if is_start { 0 } else { 1 });
                self.show_loupe(finger, handle.map(|handle| &**handle));
            }
            Gripped::Cursor { .. } => {
                let line = NSRect::new(at, NSSize::ZERO);
                self.drag_cursor(|| self.offset_at(at).map(|to| self.within_line(to, line)));
                self.show_loupe(finger, Some(&self.handles().cursorView()));
            }
            Gripped::Composition => self.drag_cursor(|| self.place_in_composition(finger)),
        }
    }

    fn drag_cursor(&self, to: impl Fn() -> Option<usize>) {
        if to().is_some_and(|to| self.document().selection() != (to..to)) {
            self.begin_drag();
            // The keyboard may have corrected the word at the cursor.
            if let Some(to) = to() {
                self.select(to..to);
            }
        }
    }

    /// Shows the loupe while a held finger moves the cursor.
    pub(super) fn follow_finger(&self) {
        let held = self.ivars().touches.borrow().held().map(|finger| finger.at);
        if let Some((x, y)) = held
            && self.document().selection().is_empty()
        {
            let cursor = self.handles().cursorView();
            self.show_loupe(self.point(LogicalPoint::new(x, y)), Some(&cursor));
        }
    }

    /// Shows the loupe or moves it, with the line of the cursor in it.
    fn show_loupe(&self, finger: NSPoint, from: Option<&UIView>) {
        let document = self.document();
        if document.len() == 0 || self.is_composing() {
            return self.hide_loupe();
        }
        let cursor = match document.cursor.cmp(&document.anchor) {
            Ordering::Less => self.caret(document.cursor, TextCursorAffinity::NextCharacter),
            Ordering::Equal => self.cursor_rect(),
            Ordering::Greater => self.caret(document.cursor, TextCursorAffinity::PreviousCharacter),
        };
        let shown = self.ivars().loupe.borrow().clone();
        let loupe = shown.or_else(|| {
            self.place_handles();
            let loupe = UITextLoupeSession::beginLoupeSessionAtPoint_fromSelectionWidgetView_inView(
                finger, from, self,
            );
            self.ivars().loupe.replace(loupe.clone());
            loupe
        });
        if let Some(loupe) = loupe {
            loupe.moveToPoint_withCaretRect_trackingCaret(finger, cursor, true);
            self.hold_cursor(true);
        }
    }

    /// The cursor doesn't blink in the loupe.
    fn hold_cursor(&self, holds: bool) {
        if let Some(adapter) = self.ivars().window_adapter.upgrade() {
            WindowInner::from_pub(adapter.window()).hold_text_cursor(holds);
        }
    }

    pub(super) fn hide_loupe(&self) {
        if let Some(loupe) = self.ivars().loupe.take() {
            // The text may be gone already.
            if self.with_text_input(|_, _, _| ()).is_some() {
                self.place_handles();
            }
            loupe.invalidate();
            self.hold_cursor(false);
        }
    }
}
