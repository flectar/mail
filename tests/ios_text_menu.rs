//! When the edit menu of iOS comes and goes over a text of the app
//! (crates/i-slint-backend-winit/ios/text_input/touches.rs). The rules are those of
//! UIKit's own text fields, as a probe saw them on iOS 18.6, 26.5 and 27.2.
#[rustfmt::skip] // It is formatted as the rest of its crate.
#[path = "../crates/i-slint-backend-winit/ios/text_input/touches.rs"]
mod touches;

use std::ops::Range;
use std::time::{Duration, Instant};
use touches::{
    AT_CURSOR, Menu, Near, Selected, Touches, drags_to, reaches_composition, reaches_cursor,
};

const SOON: Menu = Menu::Show {
    after: Duration::ZERO,
};
const AFTER_A_WAIT: Menu = Menu::Show { after: AT_CURSOR };

/// "alpha beta gamma" with a finger on it, whose letters are 10 px wide, and
/// what the text does with a finger.
struct Screen {
    touches: Touches<&'static str>,
    now: Instant,
    selected: Range<usize>,
    /// Something is being composed.
    composes: bool,
    /// The menu is still to come.
    is_due: bool,
}

impl Screen {
    fn new(selected: Range<usize>) -> Self {
        Self {
            touches: Touches::default(),
            now: Instant::now(),
            selected,
            composes: false,
            is_due: false,
        }
    }

    fn wait(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
    }

    fn selected(&self) -> Option<Selected<&'static str>> {
        let range = self.selected.clone();
        (!self.composes).then_some(Selected {
            input: "line",
            range,
        })
    }

    fn lands(&mut self, at: f32) {
        self.lands_at((at, 20.0), None);
    }

    fn lands_at(&mut self, at: (f32, f32), near: Option<Near>) {
        let is_due = std::mem::take(&mut self.is_due);
        let selected = self.selected();
        self.touches.lands(1, at, self.now, selected, is_due, near);
    }

    /// Whether the finger has the cursor from now on.
    fn picks_up(&mut self) -> bool {
        let finger = self.touches.picks_up_cursor(self.now);
        finger.is_some_and(|finger| finger.id == 1)
    }

    fn selects(&mut self, selected: Range<usize>) {
        self.touches.presses_text();
        self.selected = selected;
    }

    /// What the menu does, which is then so.
    fn menu(&mut self, menu: Menu) -> Menu {
        match menu {
            Menu::Leave => {}
            Menu::Hide => self.touches.menu_goes(self.now),
            Menu::Show { .. } => self.touches.menu_came(),
        }
        menu
    }

    fn moves(&mut self, at: f32) -> Menu {
        let menu = self.touches.moves(1, (at, 20.0));
        self.menu(menu)
    }

    fn lifts(&mut self) -> Menu {
        let menu = self.touches.lifts(1, self.now, self.selected());
        self.menu(menu)
    }

    /// Where the finger is, once it is held.
    fn held_at(&self) -> Option<f32> {
        self.touches.held().map(|finger| finger.at.0)
    }

    /// A tap that leaves `selected` behind.
    fn tap(&mut self, at: f32, selected: Range<usize>) -> Menu {
        self.lands(at);
        self.wait(60);
        self.selects(selected);
        let menu = self.lifts();
        self.wait(1000);
        menu
    }

    /// Two taps, of which the second selects `word`.
    fn double_tap(&mut self, at: f32, word: Range<usize>) -> Menu {
        self.tap(at, word.start..word.start);
        self.now -= Duration::from_millis(860);
        self.lands(at + 2.0);
        self.selects(word);
        self.wait(60);
        let menu = self.lifts();
        self.wait(1000);
        menu
    }
}

#[test]
fn a_tap_where_the_cursor_is_opens_and_closes_the_menu() {
    let mut screen = Screen::new(3..3);
    assert_eq!(screen.tap(60.0, 6..6), Menu::Hide, "the cursor goes there");
    assert_eq!(screen.tap(60.0, 6..6), AFTER_A_WAIT);
    assert_eq!(screen.tap(60.0, 6..6), Menu::Hide, "it was open");
    assert_eq!(screen.tap(60.0, 6..6), AFTER_A_WAIT);
    assert_eq!(screen.tap(110.0, 11..11), Menu::Hide, "elsewhere");
}

#[test]
fn a_double_tap_opens_the_menu_for_the_word() {
    let mut screen = Screen::new(3..3);
    assert_eq!(screen.double_tap(70.0, 6..10), SOON);
    assert_eq!(screen.tap(80.0, 6..10), Menu::Hide, "on the selection");
    assert_eq!(screen.tap(80.0, 6..10), SOON, "again");
    assert_eq!(screen.tap(120.0, 11..11), Menu::Hide, "beside it");

    screen.double_tap(70.0, 6..10);
    assert_eq!(screen.double_tap(120.0, 11..16), SOON, "another word");
}

/// The text keeps the selection for the first tap, and the second one selects
/// the same word again.
#[test]
fn a_double_tap_on_the_selected_word_leaves_the_menu_open() {
    let mut screen = Screen::new(3..3);
    screen.double_tap(70.0, 6..10);
    screen.lands(70.0);
    screen.selects(6..10);
    screen.wait(60);
    assert_eq!(screen.lifts(), Menu::Hide);
    screen.wait(140);
    screen.lands(70.0);
    screen.selects(6..10);
    screen.wait(60);
    assert_eq!(screen.lifts(), SOON);
}

#[test]
fn a_second_tap_that_goes_on_selects_and_opens_the_menu() {
    let mut screen = Screen::new(6..6);
    screen.lands(70.0);
    screen.wait(60);
    screen.selects(6..6);
    assert_eq!(screen.lifts(), AFTER_A_WAIT);
    screen.wait(100);
    screen.lands(70.0);
    screen.selects(6..10);
    screen.wait(100);
    assert_eq!(screen.moves(130.0), Menu::Hide);
    screen.selects(6..16);
    assert_eq!(screen.moves(150.0), Menu::Leave);
    screen.wait(300);
    assert_eq!(screen.lifts(), SOON);
}

/// It has the cursor once that has come to it.
#[test]
fn a_held_finger_moves_the_cursor_without_a_menu() {
    let mut screen = Screen::new(3..3);
    screen.tap(30.0, 3..3);
    screen.lands(70.0);
    screen.wait(490);
    assert!(!screen.touches.begins_to_hold(screen.now));
    screen.wait(10);
    assert!(screen.touches.begins_to_hold(screen.now));
    assert!(!screen.touches.begins_to_hold(screen.now), "only once");
    assert_eq!(screen.held_at(), None, "the cursor isn't there yet");
    screen.selects(7..7);
    let finger = screen.touches.held().unwrap();
    assert_eq!((finger.id, finger.at), (1, (70.0, 20.0)));
    assert_eq!(finger.before.as_ref().unwrap().range, 3..3);
    assert!(!screen.touches.taps_text(1, screen.now));
    screen.touches.is_cancelled(1);
    assert_eq!(screen.held_at(), None);
    assert_eq!(screen.lifts(), Menu::Leave);

    // One that doesn't go on.
    screen.selects(9..9);
    screen.wait(1000);
    screen.lands(70.0);
    screen.wait(500);
    screen.selects(7..7);
    screen.wait(300);
    assert_eq!(screen.lifts(), Menu::Hide);
}

#[test]
fn a_finger_that_goes_on_before_it_is_held_never_is() {
    let mut screen = Screen::new(3..3);
    screen.lands(70.0);
    screen.selects(7..7);
    screen.wait(490);
    assert_eq!(screen.held_at(), None);
    screen.moves(90.0);
    screen.wait(500);
    assert_eq!(screen.held_at(), None);
    assert!(!screen.touches.begins_to_hold(screen.now));
}

/// The timer for that can be late, so the lift asks as well.
#[test]
fn a_finger_that_lifts_late_was_held() {
    let mut screen = Screen::new(3..3);
    screen.lands(70.0);
    screen.wait(700);
    assert!(screen.touches.begins_to_hold(screen.now));
    screen.selects(7..7);
    assert_eq!(screen.lifts(), Menu::Hide);
    assert!(!screen.touches.begins_to_hold(screen.now), "none is down");
}

/// It is still one on its place if it trembles, to each side for itself.
#[test]
fn a_finger_may_tremble() {
    let mut screen = Screen::new(3..3);
    screen.lands(70.0);
    screen.selects(7..7);
    for (at, menu) in [((78.0, 28.0), Menu::Leave), ((81.0, 20.0), Menu::Hide)] {
        assert_eq!(screen.touches.moves(1, at), menu, "{at:?}");
        assert_eq!(screen.touches.taps(1, screen.now), menu == Menu::Leave);
    }
}

/// Such as the third one, for the paragraph, on a word between its handles.
#[test]
fn a_tap_soon_after_another_is_one_on_the_text() {
    let mut screen = Screen::new(3..3);
    let taps_again = |screen: &Screen, at| screen.touches.taps_again((at, 20.0), screen.now);
    assert!(!taps_again(&screen, 70.0));
    screen.lands(70.0);
    screen.wait(60);
    screen.lifts();
    assert!(taps_again(&screen, 75.0));
    assert!(!taps_again(&screen, 90.0), "elsewhere");
    screen.wait(450);
    assert!(!taps_again(&screen, 70.0), "too late");
}

#[test]
fn a_held_finger_in_an_empty_field_opens_the_menu() {
    let mut screen = Screen::new(0..0);
    screen.lands(70.0);
    screen.wait(500);
    screen.selects(0..0);
    screen.wait(500);
    assert_eq!(screen.lifts(), AFTER_A_WAIT);

    // UIKit has put it away as the finger landed.
    screen.wait(1000);
    screen.lands(70.0);
    screen.wait(500);
    screen.selects(0..0);
    screen.wait(500);
    assert_eq!(screen.lifts(), AFTER_A_WAIT, "again");
}

/// So it is where the cursor is in a text, while a selection keeps still.
#[test]
fn a_finger_held_where_the_cursor_is_opens_the_menu() {
    let mut screen = Screen::new(14..14);
    for _ in 0..2 {
        screen.lands(140.0);
        screen.wait(500);
        screen.selects(14..14);
        screen.wait(300);
        assert_eq!(screen.lifts(), AFTER_A_WAIT);
        screen.wait(1000);
    }

    screen.double_tap(70.0, 6..10);
    screen.lands(80.0);
    screen.selects(6..10);
    screen.wait(800);
    assert_eq!(screen.lifts(), Menu::Hide, "on the selection");
}

#[test]
fn a_scroll_hides_the_menu_until_the_finger_lifts() {
    let mut screen = Screen::new(3..3);
    screen.double_tap(70.0, 6..10);
    screen.lands(70.0);
    screen.wait(30);
    assert_eq!(screen.moves(40.0), Menu::Hide);
    screen.wait(300);
    let after = Duration::from_millis(100);
    assert_eq!(screen.lifts(), Menu::Show { after });

    // The next finger comes before the menu does.
    screen.touches.menu_goes(screen.now);
    screen.wait(280);
    for is_due in [true, false] {
        screen.is_due = is_due;
        screen.lands(70.0);
        screen.wait(30);
        assert_eq!(screen.moves(40.0), Menu::Hide);
        screen.wait(300);
        let menu = if is_due {
            Menu::Show { after }
        } else {
            Menu::Hide
        };
        assert_eq!(screen.lifts(), menu, "due: {is_due}");
        screen.touches.menu_goes(screen.now);
        screen.wait(1000);
    }

    // Without a selection it stays away, and so it does if it was away.
    screen.wait(1000);
    screen.tap(110.0, 11..11);
    screen.tap(110.0, 11..11);
    for _ in 0..2 {
        screen.lands(70.0);
        assert_ne!(screen.moves(40.0), Menu::Leave);
        screen.wait(300);
        assert_eq!(screen.lifts(), Menu::Hide);
        screen.selected = 6..10;
        screen.wait(1000);
    }
}

#[test]
fn a_tap_on_something_else_hides_the_menu() {
    let mut screen = Screen::new(3..3);
    screen.double_tap(70.0, 6..10);
    screen.lands(300.0);
    screen.wait(60);
    assert_eq!(screen.lifts(), Menu::Hide);
}

/// UIKit puts the menu away as a finger lands beside it.
#[test]
fn a_menu_that_the_finger_has_put_away_stays_away() {
    let mut screen = Screen::new(6..6);
    screen.tap(60.0, 6..6);
    screen.touches.menu_goes(screen.now);
    screen.wait(5);
    assert_eq!(screen.tap(60.0, 6..6), Menu::Hide);
    assert!(!screen.touches.menu_just_went(screen.now));
    assert_eq!(screen.tap(60.0, 6..6), AFTER_A_WAIT);
}

#[test]
fn another_text_input_has_no_menu_at_first() {
    let mut screen = Screen::new(0..0);
    screen
        .touches
        .lands(1, (10.0, 20.0), screen.now, None, false, None);
    screen.wait(60);
    screen.selects(0..0);
    assert_eq!(screen.lifts(), Menu::Hide);
    screen.wait(1000);
    let other = Selected {
        input: "subject",
        range: 0..0,
    };
    screen
        .touches
        .lands(1, (10.0, 60.0), screen.now, Some(other), false, None);
    screen.wait(60);
    screen.selects(0..0);
    assert_eq!(screen.lifts(), Menu::Hide);
}

#[test]
fn two_fingers_and_a_cancelled_one_leave_the_menu_alone() {
    let mut screen = Screen::new(6..6);
    screen.lands(60.0);
    let selected = screen.selected();
    screen
        .touches
        .lands(2, (90.0, 20.0), screen.now, selected, false, None);
    screen.selects(6..6);
    assert_eq!(screen.lifts(), Menu::Leave);
    assert_eq!(
        screen.touches.lifts(2, screen.now, screen.selected()),
        Menu::Leave
    );

    screen.wait(1000);
    screen.lands(60.0);
    screen.touches.is_cancelled(1);
    assert_eq!(screen.lifts(), Menu::Leave);
}

/// The cursor goes to the edge of a word only then.
#[test]
fn a_tap_is_told_from_the_rest() {
    let mut screen = Screen::new(3..3);
    let taps_text = |screen: &Screen| screen.touches.taps_text(1, screen.now);
    screen.lands(70.0);
    assert!(!taps_text(&screen), "not on the text yet");
    screen.selects(7..7);
    assert!(taps_text(&screen));
    screen.lifts();
    // The next one can be too late for the text to select a word with it.
    screen.wait(400);
    screen.lands(70.0);
    screen.selects(7..7);
    assert!(taps_text(&screen));
    screen.wait(500);
    assert!(!taps_text(&screen), "held");
}

/// UIKit's keyboard hears of a change before it is made, and corrects the word
/// at the cursor then. A finger that scrolls changes nothing.
#[test]
fn what_a_finger_may_change_is_known_before() {
    let mut screen = Screen::new(3..3);
    let taps = |screen: &Screen| screen.touches.taps(1, screen.now);

    // A tap changes something as it lifts, whatever it is on.
    screen.lands(70.0);
    screen.wait(60);
    assert!(!screen.touches.taps_twice(1));
    assert!(taps(&screen));
    screen.lifts();

    // The second one selects as it lands.
    screen.wait(100);
    screen.lands(70.0);
    assert!(screen.touches.taps_twice(1));
    let selects_along = |screen: &Screen| screen.touches.selects_along(1);
    assert!(!selects_along(&screen), "it may be on a button");
    screen.selects(6..10);
    assert!(selects_along(&screen));
    screen.moves(130.0);
    assert!(selects_along(&screen));
    assert!(!taps(&screen));
    screen.lifts();
    assert!(!selects_along(&screen));

    // One that is held does so just then, and one that scrolls not at all.
    screen.wait(1000);
    screen.lands(300.0);
    screen.wait(500);
    screen.selects(16..16);
    assert!(!taps(&screen));
    screen.lifts();
    screen.wait(1000);
    screen.lands(70.0);
    screen.wait(30);
    screen.moves(40.0);
    assert!(!taps(&screen));
    screen.lifts();
    assert!(!taps(&screen), "none is down");
}

/// The cursor in that is the keyboard's, and stays where it is with every other tap.
#[test]
fn a_tap_in_what_is_being_composed_brings_no_menu() {
    let mut screen = Screen::new(3..3);
    screen.composes = true;
    for at in [60.0, 60.0, 30.0, 300.0] {
        assert_eq!(screen.tap(at, 3..3), Menu::Leave);
    }
    screen.composes = false;
    assert_eq!(screen.tap(60.0, 3..3), AFTER_A_WAIT);
}

/// From further away along its line than from above or below.
#[test]
fn a_finger_reaches_the_cursor_from_nearby() {
    for (way, reaches) in [
        ((0.0, 0.0), true),
        ((38.0, 0.0), true),
        ((-38.0, 0.0), true),
        ((40.0, 0.0), false),
        ((32.5, 20.0), true),
        ((36.0, -20.0), false),
        ((0.0, 20.0), true),
        ((0.0, 24.0), false),
        ((0.0, -28.0), true),
        ((0.0, -32.0), false),
    ] {
        assert_eq!(reaches_cursor(way), reaches, "{way:?}");
    }
}

/// As far as WebKit has it, whose text is as high as the cursor.
#[test]
fn a_finger_reaches_what_is_being_composed_from_further_away() {
    for (way, reaches) in [
        ((0.0, 0.0), true),
        ((66.0, 0.0), true),
        ((-66.0, 0.0), true),
        ((67.0, 0.0), false),
        ((-67.0, 0.0), false),
        ((66.0, 56.0), true),
        ((0.0, -56.0), true),
        ((0.0, 57.0), false),
        ((0.0, -57.0), false),
    ] {
        assert_eq!(reaches_composition(way, 20.0), reaches, "{way:?}");
    }
}

/// Its line shows above the finger then, as in UIKit's own text fields.
#[test]
fn what_a_finger_drags_stays_behind_as_the_finger_goes_down() {
    // Lines of 20 px, and where the finger is as each next one is reached. It
    // starts in the middle of the second line.
    let (mut finger, mut ahead, mut line) = (30.0, 0.0, 1.0);
    let mut drag = |step: f64, until: f64| {
        let mut reached = Vec::new();
        while finger != until {
            finger += step;
            let to = drags_to(finger, &mut ahead, 20.0 * line + 19.0);
            let next = (to / 20.0).floor();
            if next != line {
                reached.push((finger, next));
            }
            line = next;
        }
        reached
    };
    assert_eq!(drag(-1.0, 5.0), [(19.0, 0.0)], "up at once");
    assert_eq!(drag(1.0, 90.0), [(60.0, 1.0), (80.0, 2.0)]);
    assert_eq!(drag(-1.0, 45.0), [(79.0, 1.0), (59.0, 0.0)], "still ahead");
}

#[test]
fn a_finger_near_the_cursor_soon_has_it() {
    let mut screen = Screen::new(6..6);
    let landed = screen.now;
    screen.lands_at((75.0, 20.0), Some(Near::Cursor));
    assert!(!screen.touches.is_near_composition(1));
    screen.wait(75);
    assert!(!screen.picks_up(), "not on the text yet");
    assert_eq!(screen.touches.picks_up_at(), None);
    screen.now = landed + Duration::from_millis(74);
    screen.touches.presses_text();
    let soon = landed + Duration::from_millis(75);
    assert_eq!(screen.touches.picks_up_at(), Some(soon));
    assert!(!screen.picks_up());
    screen.wait(1);
    let finger = screen.touches.picks_up_cursor(screen.now).unwrap();
    assert_eq!((finger.start, finger.landed), ((75.0, 20.0), landed));
    assert!(!screen.picks_up(), "only once");
    assert_eq!(screen.touches.picks_up_at(), None);
    screen.lifts();

    // A quick drag takes it along as well.
    screen.wait(1000);
    screen.lands_at((75.0, 20.0), Some(Near::Cursor));
    screen.touches.presses_text();
    screen.wait(30);
    screen.moves(100.0);
    assert!(!screen.picks_up());
    screen.wait(45);
    assert!(screen.picks_up());
    screen.lifts();

    // One elsewhere doesn't, nor the second of two taps, which selects.
    screen.wait(1000);
    screen.lands(150.0);
    screen.touches.presses_text();
    screen.wait(75);
    assert!(!screen.picks_up());
    screen.lifts();
    screen.wait(100);
    screen.lands_at((150.0, 20.0), Some(Near::Cursor));
    screen.touches.presses_text();
    screen.wait(75);
    assert!(!screen.picks_up());
}

/// A tap there is for the text input to know, which moves the cursor as the finger lifts.
#[test]
fn a_finger_near_what_is_being_composed_has_the_cursor_later() {
    let mut screen = Screen::new(6..6);
    screen.composes = true;
    let lands = |screen: &mut Screen| {
        screen.wait(1000);
        screen.lands_at((75.0, 20.0), Some(Near::Composition));
        assert!(screen.touches.is_near_composition(1));
        screen.touches.presses_text();
    };
    lands(&mut screen);
    screen.wait(329);
    assert!(!screen.picks_up());
    assert!(!screen.touches.taps_cursor(1, screen.now));
    screen.wait(1);
    assert!(screen.picks_up());
    assert!(!screen.picks_up(), "only once");
    assert_eq!(screen.lifts(), Menu::Leave);
    assert!(!screen.touches.is_near_composition(1), "none is down");

    // The second of two taps does the same as the first, and selects nothing.
    lands(&mut screen);
    screen.wait(60);
    screen.lifts();
    screen.wait(100);
    screen.lands_at((75.0, 20.0), Some(Near::Composition));
    screen.touches.presses_text();
    screen.wait(330);
    assert!(screen.picks_up());
    screen.lifts();

    // One that rests on something else, such as a button beside the text, never has.
    screen.wait(1000);
    screen.lands_at((75.0, 20.0), Some(Near::Composition));
    screen.wait(400);
    assert!(!screen.picks_up());
    screen.lifts();
}

/// Even up and down, as in UIKit's own text fields that scroll. What does so around the text may
/// not have let the finger through to that yet.
#[test]
fn a_finger_that_goes_on_near_what_is_being_composed_has_the_cursor() {
    let mut screen = Screen::new(6..6);
    screen.composes = true;
    for is_on_text in [true, false] {
        for (nearby, beyond) in [
            ((84.0, 20.0), (86.0, 20.0)),
            ((75.0, 29.0), (75.0, 31.0)),
            ((75.0, 11.0), (75.0, 9.0)),
        ] {
            screen.wait(1000);
            screen.lands_at((75.0, 20.0), Some(Near::Composition));
            if is_on_text {
                screen.touches.presses_text();
            }
            screen.wait(20);
            screen.touches.moves(1, nearby);
            assert!(!screen.picks_up(), "{is_on_text} {nearby:?}");
            screen.touches.moves(1, beyond);
            assert!(screen.picks_up(), "{is_on_text} {beyond:?}");
            assert!(!screen.picks_up(), "only once");
            screen.lifts();
        }
    }
}

/// As in UIKit's own text fields, that opens the menu again if it was open.
#[test]
fn a_tap_at_the_cursor_leaves_it_there_and_opens_the_menu() {
    let mut screen = Screen::new(6..6);
    for _ in 0..2 {
        screen.lands_at((75.0, 20.0), Some(Near::Cursor));
        screen.touches.presses_text();
        screen.wait(80);
        assert!(screen.touches.taps_cursor(1, screen.now));
        assert_eq!(screen.lifts(), AFTER_A_WAIT);
        assert!(!screen.touches.taps_cursor(1, screen.now), "none is down");
        screen.wait(1000);
    }

    // A quicker one is a tap like any other.
    screen.lands_at((75.0, 20.0), Some(Near::Cursor));
    screen.touches.presses_text();
    screen.wait(70);
    assert!(!screen.touches.taps_cursor(1, screen.now));
    screen.selects(10..10);
    assert_eq!(screen.lifts(), Menu::Hide);
}

/// The keyboard corrects the word that was typed last as the finger lifts, and
/// the cursor is somewhere else after that. iOS then offers there what was
/// typed, where the menu would be.
#[test]
fn a_correction_at_a_tap_keeps_the_menu_away() {
    let mut screen = Screen::new(14..14);
    screen.lands(120.0);
    screen.wait(60);
    screen.touches.word_is_corrected(screen.now);
    screen.selects(16..16);
    screen.touches.begins_with(screen.selected());
    assert_eq!(screen.lifts(), Menu::Hide);

    // The second tap has selected as it landed.
    screen.wait(100);
    screen.lands(120.0);
    screen.selects(11..16);
    screen.touches.begins_with(screen.selected());
    assert_eq!(screen.lifts(), SOON);
}

/// UIKit can correct it before the finger is known, and later as well.
#[test]
fn only_the_finger_that_has_a_word_corrected_gets_no_menu() {
    for (before_landing, after_landing, menu) in [
        (50, None, Menu::Hide),
        (1000, None, AFTER_A_WAIT),
        (1000, Some(500), Menu::Hide),
    ] {
        let mut screen = Screen::new(16..16);
        screen.touches.word_is_corrected(screen.now);
        screen.wait(before_landing);
        screen.lands(160.0);
        if let Some(held) = after_landing {
            screen.wait(held);
            screen.touches.word_is_corrected(screen.now);
        }
        screen.wait(60);
        screen.selects(16..16);
        assert_eq!(screen.lifts(), menu, "{before_landing} {after_landing:?}");

        screen.wait(1000);
        let next = match menu {
            Menu::Hide => AFTER_A_WAIT,
            _ => Menu::Hide,
        };
        assert_eq!(screen.tap(160.0, 16..16), next);
    }
}
