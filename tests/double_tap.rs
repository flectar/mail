//! Two quick taps with a finger count as a double click, as two clicks of a mouse do. No finger is
//! on the window between them, and a page that scrolls holds each press back for a moment.

use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use slint::ComponentHandle;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    export component Page inherits Window {
        width: 200px;
        height: 200px;
        // What is selected in the text on the page and in the one that scrolls.
        out property <[int]> ends: [
            still.anchor-position-byte-offset, still.cursor-position-byte-offset,
            moving.anchor-position-byte-offset, moving.cursor-position-byte-offset,
        ];
        out property <length> scrolled: -page.content-y;
        in-out property <int> clicks;
        in-out property <int> double-clicks;

        still := TextInput {
            y: 0px;
            height: 40px;
            single-line: false;
            text: "one two\nthree";
        }
        TouchArea { x: 0px; y: 40px; width: 100px; height: 40px; }
        TouchArea {
            x: 100px;
            y: 40px;
            width: 100px;
            height: 40px;
            clicked => { root.clicks += 1; }
            double-clicked => { root.double-clicks += 1; }
        }
        page := Flickable {
            y: 100px;
            height: 100px;
            content-height: 400px;
            moving := TextInput {
                y: 0px;
                height: 60px;
                single-line: false;
                text: "one two\nthree";
            }
        }
    }
}

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

/// The page, and a finger on it, or a mouse.
struct Finger(Page);

impl Finger {
    fn new() -> Self {
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let page = Page::new().unwrap();
        page.show().unwrap();
        wait(1000);
        Self(page)
    }

    fn is(&self, phase: TouchPhase, x: f32, y: f32) {
        self.was(phase, x, y, None);
    }

    /// The finger did this at a time that its phone tells.
    fn was(&self, phase: TouchPhase, x: f32, y: f32, at: Option<Duration>) {
        self.0
            .window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(x, y),
                phase,
                event_time: at.map(Into::into),
                history: Default::default(),
            }));
    }

    /// Two quick taps come a tenth of a second after each other.
    fn taps(&self, x: f32, y: f32, rests: u64) {
        self.is(TouchPhase::Started, x, y);
        wait(rests);
        self.is(TouchPhase::Ended, x, y);
        wait(100);
    }

    /// The same for a mouse.
    fn mouse(&self, is_down: bool, x: f32, y: f32, at: Option<Duration>) {
        let (position, button) = (LogicalPoint::new(x, y), PointerEventButton::Left);
        let (click_count, touch_finger_id) = (0, 0);
        let event = if is_down {
            BackendMouseEvent::Pressed {
                position,
                button,
                click_count,
                touch_finger_id,
            }
        } else {
            BackendMouseEvent::Released {
                position,
                button,
                click_count,
                touch_finger_id,
            }
        };
        let event_time = at.map(Into::into);
        self.0
            .window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Mouse {
                event,
                event_time,
            }));
    }

    fn selected(&self, scrolls: bool) -> (i32, i32) {
        use slint::Model;
        let ends: Vec<i32> = self.0.get_ends().iter().collect();
        let at = if scrolls { 2 } else { 0 };
        (ends[at], ends[at + 1])
    }
}

fn wait(milliseconds: u64) {
    for _ in 0..milliseconds.div_ceil(10) {
        CLOCK.set(CLOCK.get() + Duration::from_millis(10));
        slint::platform::update_timers_and_animations();
    }
}

#[test]
fn two_taps_select_a_word_and_three_a_paragraph() {
    let finger = Finger::new();
    for (scrolls, y) in [(false, 8.), (true, 108.)] {
        // A page that scrolls gives a press on after a tenth of a second, or as the finger lifts.
        for rests in [0, 150] {
            let what = format!("scrolls {scrolls}, rests {rests} ms");
            wait(1000);
            finger.taps(3., y, rests);
            let (anchor, cursor) = finger.selected(scrolls);
            assert_eq!(anchor, cursor, "one tap, {what}");
            finger.taps(3., y, rests);
            assert_eq!(finger.selected(scrolls), (0, 3), "two, {what}");
            finger.taps(3., y, rests);
            assert_eq!(finger.selected(scrolls), (0, 7), "three, {what}");
            wait(1000);
            finger.taps(3., y, rests);
            let (anchor, cursor) = finger.selected(scrolls);
            assert_eq!(anchor, cursor, "a later one, {what}");
        }
    }
}

/// A busy phone may get to a tap or a click late.
#[test]
fn they_count_by_when_they_were_made() {
    let finger = Finger::new();
    for (made, handled, doubles) in [(200, 800, 1), (800, 200, 0)] {
        for by_mouse in [false, true] {
            finger.0.set_double_clicks(0);
            wait(2000);
            let first = CLOCK.get();
            for (waits, at) in [(0, 0), (handled, made)] {
                wait(waits);
                for (phase, rests) in [(TouchPhase::Started, 0), (TouchPhase::Ended, 20)] {
                    let at = Some(first + Duration::from_millis(at + rests));
                    if by_mouse {
                        finger.mouse(phase == TouchPhase::Started, 150., 60., at);
                    } else {
                        finger.was(phase, 150., 60., at);
                    }
                }
            }
            let what = format!("mouse {by_mouse}, {made} ms apart, handled {handled} ms apart");
            assert_eq!(finger.0.get_double_clicks(), doubles, "{what}");
        }
    }
}

#[test]
fn two_taps_count_on_one_thing_only() {
    let finger = Finger::new();
    finger.taps(103., 60., 0);
    finger.taps(103., 60., 0);
    assert_eq!(
        (finger.0.get_clicks(), finger.0.get_double_clicks()),
        (2, 1)
    );
    // Close by, but on the area beside it first.
    wait(1000);
    finger.taps(98., 60., 0);
    finger.taps(103., 60., 0);
    assert_eq!(
        (finger.0.get_clicks(), finger.0.get_double_clicks()),
        (3, 1)
    );
}

/// A finger doesn't come down twice at one place.
#[test]
fn the_second_tap_may_be_beside_the_first() {
    let finger = Finger::new();
    for (apart, doubles) in [(39., 1), (41., 0)] {
        finger.0.set_double_clicks(0);
        wait(1000);
        finger.taps(110., 60., 0);
        finger.taps(110. + apart, 60., 0);
        assert_eq!(
            finger.0.get_double_clicks(),
            doubles,
            "{apart} px beside it"
        );
    }
}

#[test]
fn a_finger_that_scrolls_does_not_tap() {
    let finger = Finger::new();
    finger.taps(3., 108., 0);
    finger.is(TouchPhase::Started, 3., 108.);
    for y in [98., 88.] {
        wait(20);
        finger.is(TouchPhase::Moved, 3., y);
    }
    wait(100);
    finger.is(TouchPhase::Ended, 3., 88.);
    assert!(finger.0.get_scrolled() > 0.);
    // The text may be a little further up by now.
    finger.taps(3., 102., 0);
    let (anchor, cursor) = finger.selected(true);
    assert_eq!(anchor, cursor, "the first tap after it");
}
