//! Two quick taps with a finger count as a double click, as two clicks of a mouse do. No finger is
//! on the window between them, and a page that scrolls holds each press back for a moment. In a
//! text they select the word there.

use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Clipboard, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    export component Page inherits Window {
        width: 200px;
        height: 220px;
        // What is selected in the text on the page and in the one that scrolls.
        out property <[int]> ends: [
            still.anchor-position-byte-offset, still.cursor-position-byte-offset,
            moving.anchor-position-byte-offset, moving.cursor-position-byte-offset,
        ];
        out property <length> scrolled: -page.content-y;
        in property <string> text: "one two\nthree";
        // Where the texts "one two three" wrap.
        in property <length> text-width: 200px;
        in property <bool> secret;
        public function copy-what-is-read() {
            read.copy();
            wraps.copy();
        }
        in-out property <int> clicks;
        in-out property <int> double-clicks;
        in-out property <int> opened;
        out property <bool> marks-link: links.has-selection;

        still := TextInput {
            x: 0px;
            y: 0px;
            width: root.text-width;
            height: 40px;
            single-line: false;
            wrap: word-wrap;
            text: root.text;
            input-type: root.secret ? InputType.password : InputType.text;
        }
        read := StyledText {
            x: 0px;
            y: 80px;
            width: 100px;
            height: 20px;
            text: @markdown("one, two");
            selectable: true;
        }
        wraps := StyledText {
            x: 100px;
            y: 80px;
            width: root.text-width;
            height: 20px;
            text: @markdown("one two three");
            selectable: true;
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
        links := StyledText {
            y: 200px;
            height: 20px;
            text: @markdown("one [two](https://example.com) three");
            selectable: true;
            link-clicked => { root.opened += 1; }
        }
        page := Flickable {
            y: 100px;
            height: 100px;
            content-height: 400px;
            moving := TextInput {
                y: 0px;
                height: 60px;
                single-line: false;
                text: root.text;
            }
        }
    }
}

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static COPIED: RefCell<String> = const { RefCell::new(String::new()) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
    fn set_clipboard_text(&self, text: &str, _: Clipboard) {
        COPIED.set(text.into());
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

    fn clicks(&self, x: f32, y: f32) {
        self.mouse(true, x, y, None);
        self.mouse(false, x, y, None);
    }

    /// The middle of each letter in the first line, from where a click puts the cursor.
    fn middles(&self, text: &str) -> Vec<f32> {
        self.0.set_text(text.into());
        let mut places = (0..800).map(|step| step as f32 / 4.);
        let ends = text
            .char_indices()
            .map(|(at, letter)| at + letter.len_utf8());
        ends.map(|end| {
            places
                .find(|x| {
                    wait(1000);
                    self.clicks(*x, 8.);
                    self.selected(false).1 == end as i32
                })
                .unwrap()
        })
        .collect()
    }

    fn selected(&self, scrolls: bool) -> (i32, i32) {
        use slint::Model;
        let ends: Vec<i32> = self.0.get_ends().iter().collect();
        let at = if scrolls { 2 } else { 0 };
        (ends[at], ends[at + 1])
    }

    /// Where the link begins.
    fn link(&self) -> f32 {
        let opens = |x: &f32| {
            wait(1000);
            self.0.set_opened(0);
            self.taps(*x, 208., 0);
            self.0.get_opened() == 1
        };
        let start = (0..200).map(|x| x as f32).find(opens).expect("a link");
        wait(1000);
        start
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

/// The text field of an iPhone asks before the finger is on the text, as its edit menu and handles
/// go by the same count (crates/i-slint-backend-winit/ios/text_input.rs).
#[test]
fn a_second_tap_is_known_as_it_lands() {
    let finger = Finger::new();
    let taps_again = |x, y, at: Duration| {
        WindowInner::from_pub(finger.0.window()).taps_again(LogicalPoint::new(x, y), at.into())
    };
    assert!(!taps_again(150., 60., CLOCK.get()), "nothing was tapped");
    for (apart, later) in [(0., 499), (0., 500), (39., 100), (41., 100)] {
        finger.0.set_double_clicks(0);
        wait(2000);
        finger.taps(110., 60., 0);
        let at = CLOCK.get() - Duration::from_millis(100) + Duration::from_millis(later);
        let again = taps_again(110. + apart, 60., at);
        finger.was(TouchPhase::Started, 110. + apart, 60., Some(at));
        finger.was(TouchPhase::Ended, 110. + apart, 60., Some(at));
        let what = format!("{apart} px beside it, {later} ms later");
        assert_eq!(again, finger.0.get_double_clicks() == 1, "{what}");
        assert_eq!(again, later < 500 && apart < 40., "{what}");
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

/// A finger that missed a small link taps once more, on the link then.
#[test]
fn a_tap_right_after_one_that_missed_opens_a_link() {
    let finger = Finger::new();
    let tap = |x: f32| {
        finger.0.set_opened(0);
        finger.taps(x, 208., 0);
        (finger.0.get_opened(), finger.0.get_marks_link())
    };
    let link = finger.link();
    assert_eq!(tap(link - 5.), (0, false), "beside it");
    assert_eq!(tap(link + 5.), (1, false), "on it");
    assert_eq!(tap(link + 10.), (0, true), "twice on it selects a word");
}

/// A finger always moves a little while it taps.
#[test]
fn a_tap_that_moves_a_little_opens_a_link() {
    let finger = Finger::new();
    let start = finger.link() + 1.;
    let tap = |way: f32| {
        finger.0.set_opened(0);
        finger.is(TouchPhase::Started, start, 208.);
        finger.is(TouchPhase::Moved, start + way, 208.);
        finger.is(TouchPhase::Ended, start + way, 208.);
        wait(1000);
        (finger.0.get_opened(), finger.0.get_marks_link())
    };
    assert_eq!(tap(8.), (1, false));
    assert_eq!(tap(12.), (0, true), "a longer way selects");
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

/// The parts of a text that are selected as one, by the letter that is hit.
const PARTS: [&str; 8] = ["one", ",", " ", "two", "  ", "ten", "日", "本"];

#[test]
fn two_clicks_select_what_is_under_the_pointer() {
    let page = Finger::new();
    let text = PARTS.concat();
    let middles = page.middles(&text);
    let mut start = 0;
    for part in PARTS {
        let end = start + part.len();
        for (letter, middle) in text.char_indices().map(|(at, _)| at).zip(&middles) {
            if !(start..end).contains(&letter) {
                continue;
            }
            for x in [middle - 0.5, middle + 0.5] {
                wait(1000);
                page.clicks(x, 8.);
                page.clicks(x, 8.);
                let selected = page.selected(false);
                assert_eq!(selected, (start as i32, end as i32), "{part:?} at {x}");
            }
        }
        start = end;
    }

    // A drag goes on by whole words, and the first one stays selected.
    wait(1000);
    page.clicks(middles[5], 8.);
    page.mouse(true, middles[5], 8., None);
    for (letter, selected) in [(5, (5, 8)), (1, (8, 0)), (6, (8, 5)), (11, (5, 13))] {
        let position = slint::LogicalPosition::new(middles[letter] + 0.5, 8.);
        page.0
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        assert_eq!(page.selected(false), selected, "to letter {letter}");
    }
    page.mouse(false, middles[11], 8., None);
}

/// A finger isn't as exact.
#[test]
fn two_taps_beside_a_word_select_it() {
    let finger = Finger::new();
    let text = PARTS.concat();
    let middles = finger.middles(&text);
    for (letter, left, right) in [
        (2, (0, 3), (0, 3)),
        (3, (0, 3), (3, 4)),
        (4, (4, 5), (5, 8)),
        (8, (5, 8), (8, 10)),
        (9, (8, 10), (10, 13)),
        (13, (13, 16), (13, 16)),
        (14, (16, 19), (16, 19)),
    ] {
        for (x, selected) in [
            (middles[letter] - 0.5, left),
            (middles[letter] + 0.5, right),
        ] {
            wait(1000);
            finger.taps(x, 8., 0);
            finger.taps(x, 8., 0);
            assert_eq!(finger.selected(false), selected, "letter {letter} at {x}");
        }
    }
}

/// Nor is it on a text that is only there to read.
#[test]
fn two_taps_beside_a_word_to_read_select_it() {
    let page = Finger::new();
    let middles = page.middles("one, two");
    for (x, by_finger, by_mouse) in [
        (middles[3] - 0.5, "one", ","),
        (middles[4] + 0.5, "two", " "),
        (middles[6] - 0.5, "two", "two"),
    ] {
        for (is_finger, selected) in [(true, by_finger), (false, by_mouse)] {
            wait(1000);
            for _ in 0..2 {
                match is_finger {
                    true => page.taps(x, 88., 0),
                    false => page.clicks(x, 88.),
                }
            }
            page.0.invoke_copy_what_is_read();
            assert_eq!(COPIED.take(), selected, "finger {is_finger} at {x}");
        }
    }
}

/// Behind the end of a line that wraps, the next word is in the line below.
#[test]
fn two_taps_behind_a_line_select_its_last_word() {
    let page = Finger::new();
    let text = "one two three";
    let end = page.middles("one two")[6] + 10.;
    page.0.set_text(text.into());
    page.0.set_text_width(end + 5.);
    for (is_finger, selected) in [(true, "two"), (false, " ")] {
        for (x, y) in [(end, 8.), (100. + end, 88.)] {
            wait(1000);
            for _ in 0..2 {
                match is_finger {
                    true => page.taps(x, y, 0),
                    false => page.clicks(x, y),
                }
            }
            let taken = if y < 40. {
                let (anchor, cursor) = page.selected(false);
                text[anchor as usize..cursor as usize].to_owned()
            } else {
                page.0.invoke_copy_what_is_read();
                COPIED.take()
            };
            assert_eq!(taken, selected, "finger {is_finger} at {y}");
        }
    }

    // So it is for one that goes on to there from another word.
    wait(1000);
    page.taps(3., 8., 0);
    page.is(TouchPhase::Started, 3., 8.);
    page.is(TouchPhase::Moved, end, 8.);
    assert_eq!(page.selected(false), (0, 7), "dragged");
    page.is(TouchPhase::Ended, end, 8.);
}

/// Where a password has a space or a sign is nobody's business.
#[test]
fn two_clicks_select_a_whole_password() {
    let page = Finger::new();
    page.0.set_text("one, two".into());
    for (secret, selected) in [(false, (0, 3)), (true, (0, 8))] {
        page.0.set_secret(secret);
        wait(1000);
        page.clicks(5., 8.);
        page.clicks(5., 8.);
        assert_eq!(page.selected(false), selected, "a mouse, secret {secret}");
        wait(1000);
        page.taps(5., 8., 0);
        page.taps(5., 8., 0);
        assert_eq!(page.selected(false), selected, "a finger, secret {secret}");
    }
}

#[test]
fn a_mouse_clicks_twice_at_nearly_one_place() {
    let page = Finger::new();
    for (apart, doubles) in [(9., 1), (11., 0)] {
        page.0.set_double_clicks(0);
        wait(1000);
        page.clicks(110., 60.);
        page.clicks(110. + apart, 60.);
        assert_eq!(page.0.get_double_clicks(), doubles, "{apart} px beside it");
    }
}

/// One that goes along a line soon gets a little above it.
#[test]
fn a_finger_above_the_text_stays_in_the_first_line() {
    let page = Finger::new();
    let middles = page.middles("one two");
    for (y, by_finger, by_mouse) in [(8., 6, 6), (-12., 6, 0)] {
        wait(1000);
        page.is(TouchPhase::Started, middles[1], 8.);
        page.is(TouchPhase::Moved, middles[5], y);
        assert_eq!(page.selected(false).1, by_finger, "a finger at {y}");
        page.is(TouchPhase::Ended, middles[5], y);

        wait(1000);
        page.mouse(true, middles[1], 8., None);
        let position = slint::LogicalPosition::new(middles[5], y);
        page.0
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        assert_eq!(page.selected(false).1, by_mouse, "a mouse at {y}");
        page.mouse(false, middles[5], y, None);
    }
}
