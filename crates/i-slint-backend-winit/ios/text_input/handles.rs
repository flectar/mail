// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! The handles at the ends of a selection and the loupe over the text at a finger.
//!
//! UIKit draws both, and asks the view of the text where the selection is:
//! <https://developer.apple.com/documentation/uikit/adopting-system-selection-ui-in-custom-text-views>
//! Slint itself draws the cursor and the selection, and the window has the touches, so what a
//! finger does to a handle is decided here.

use std::cmp::Ordering;

use objc2_ui_kit::{
    UIColor, UICoordinateSpace, UITextCursorView, UITextLoupeSession,
    UITextSelectionDisplayInteraction, UITextSelectionHighlightView,
};

use super::*;

/// How far from a handle a finger still takes it, which makes that as large as Apple asks for:
/// <https://developer.apple.com/design/human-interface-guidelines/accessibility>
const REACH: f64 = 22.;
/// From the line to the middle of the round end of a handle.
const TO_KNOB: f64 = 6.;
/// A finger that goes on for less than this only trembles.
pub(super) const TREMBLES: f32 = 4.;
/// How long UIKit waits after a selection was dragged, as it was seen on iOS 26.5 and 27.2.
pub(super) const MENU_AFTER_DRAG: Duration = Duration::from_millis(230);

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
    /// In place of UIKit's own cursor and selection, as Slint draws them.
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[name = "SlintTextUndrawnView"]
    struct Undrawn;

    unsafe impl UITextCursorView for Undrawn {
        #[unsafe(method(isBlinking))]
        fn is_blinking(&self) -> bool {
            false
        }

        #[unsafe(method(setBlinking:))]
        fn set_blinking(&self, _blinking: bool) {}

        #[unsafe(method(resetBlinkAnimation))]
        fn reset_blink_animation(&self) {}
    }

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

/// A finger that came down on a handle.
pub(super) struct Grip {
    pub(super) finger: i32,
    pub(super) landed: (LogicalPoint, Instant),
    is_start: bool,
    /// The end of the selection that stays where it is.
    other_end: usize,
    /// From the finger to the middle of the line.
    to_line: (f64, f64),
    pub(super) drags: bool,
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
            unsafe {
                handles.setCursorView(&Undrawn::view(self.mtm()));
                handles.setHighlightView(&Undrawn::view(self.mtm()));
            }
            handles.setActivated(true);
            handles
        })
    }

    /// Whether a line shows, rather than being scrolled away.
    fn shows(&self, line: NSRect) -> bool {
        self.visible_part().is_some_and(|clip| {
            let middle = line.origin.y + line.size.height / 2.;
            (clip.origin.y..=clip.origin.y + clip.size.height).contains(&middle)
                && (clip.origin.x - 1.0..=clip.origin.x + clip.size.width + 1.0)
                    .contains(&line.origin.x)
        })
    }

    /// Keeps the handles and the loupe at the text.
    pub(super) fn follow_selection(&self) {
        let selection = self.document().selection();
        let ends = (!selection.is_empty()).then(|| {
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
            let handles = self.handles();
            handles.setNeedsSelectionUpdate();
            handles.layoutManagedSubviews();
            if let Some(ends) = ends {
                let handles = handles.handleViews().to_vec();
                for (handle, shows) in handles.iter().zip([ends.start.1, ends.end.1]) {
                    handle.setHidden(!shows);
                }
            }
        }
        self.follow_finger();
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
    pub(super) fn grip(&self, finger: i32, at: LogicalPoint) -> Option<Grip> {
        let ends = self.ivars().ends.get()?;
        let NSPoint { x, y } = self.point(at);
        let distance = |(line, shows): (NSRect, bool), is_start: bool| {
            let middle = line.origin.y + line.size.height / 2.;
            let (top, bottom) = match is_start {
                true => (line.origin.y - TO_KNOB, middle),
                false => (middle, line.origin.y + line.size.height + TO_KNOB),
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
        Some(Grip {
            finger,
            landed: (at, Instant::now()),
            is_start,
            other_end: if is_start { selection.end } else { selection.start },
            to_line: (line.origin.x - x, line.origin.y + line.size.height / 2. - y),
            drags: false,
        })
    }

    /// Takes the end of the selection along with the finger on its handle.
    pub(super) fn drag_handle(&self, grip: &Grip, finger: LogicalPoint) {
        self.hide_menu();
        let finger = self.point(finger);
        let mut at = NSPoint::new(finger.x + grip.to_line.0, finger.y + grip.to_line.1);
        let mut within = |top: f64, bottom: f64| at.y = at.y.max(top).min(bottom.max(top));
        // One line beyond what shows has the text scroll by that.
        if let Some(clip) = self.visible_part() {
            within(clip.origin.y - 1., clip.origin.y + clip.size.height + 1.);
        }
        // Above the first line it stays in that, and so it does below the last one.
        let first = self.caret(0, TextCursorAffinity::NextCharacter);
        let last = self.caret(self.document().len(), TextCursorAffinity::PreviousCharacter);
        within(first.origin.y + first.size.height / 2., last.origin.y + last.size.height / 2.);
        let Some(to) = self.offset_at(at) else { return };
        if to != grip.other_end {
            self.change(false, || self.select_between(grip.other_end, to));
        }
        let handles = self.handles().handleViews().to_vec();
        let handle = handles.get(if grip.is_start { 0 } else { 1 });
        self.show_loupe(finger, handle.map(|handle| &**handle));
    }

    /// Shows the loupe while a held finger moves the cursor.
    pub(super) fn follow_finger(&self) {
        let held = self.ivars().touches.borrow().held_at(Instant::now());
        let document = self.document();
        if let Some((x, y)) = held
            && document.selection().is_empty()
            && document.len() > 0
        {
            let cursor = self.handles().cursorView();
            self.show_loupe(self.point(LogicalPoint::new(x, y)), Some(&cursor));
        }
    }

    /// Shows the loupe or moves it, with the line of the cursor in it.
    fn show_loupe(&self, finger: NSPoint, from: Option<&UIView>) {
        let document = self.document();
        let cursor = match document.cursor.cmp(&document.anchor) {
            Ordering::Less => self.caret(document.cursor, TextCursorAffinity::NextCharacter),
            Ordering::Equal => self.cursor_rect(),
            Ordering::Greater => self.caret(document.cursor, TextCursorAffinity::PreviousCharacter),
        };
        let shown = self.ivars().loupe.borrow().clone();
        let loupe = shown.or_else(|| {
            let loupe = UITextLoupeSession::beginLoupeSessionAtPoint_fromSelectionWidgetView_inView(
                finger, from, self,
            );
            self.ivars().loupe.replace(loupe.clone());
            loupe
        });
        if let Some(loupe) = loupe {
            loupe.moveToPoint_withCaretRect_trackingCaret(finger, cursor, true);
        }
    }

    pub(super) fn hide_loupe(&self) {
        if let Some(loupe) = self.ivars().loupe.take() {
            loupe.invalidate();
        }
    }
}
