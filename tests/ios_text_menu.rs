//! When the edit menu of iOS comes and goes over a text of the app
//! (crates/i-slint-backend-winit/ios/text_input/touches.rs). The rules are those of
//! UIKit's own text fields, as a probe saw them on iOS 18.6, 26.5 and 27.2.
#[rustfmt::skip] // It is formatted as the rest of its crate.
#[path = "../crates/i-slint-backend-winit/ios/text_input/touches.rs"]
mod touches;

use std::ops::Range;
use std::time::{Duration, Instant};
use touches::{
    AT_CURSOR, Menu, MenuOf, Near, Selected, Step, Touches, drags_to, reaches_composition,
    reaches_cursor,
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
    /// The next finger goes on with the tap before.
    taps_again: bool,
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
            taps_again: false,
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
        let taps_again = std::mem::take(&mut self.taps_again);
        let selected = self.selected();
        self.touches
            .lands(1, (at, self.now), taps_again, selected, is_due, near);
    }

    /// The second of two taps lands.
    fn lands_again(&mut self, at: f32) {
        self.taps_again = true;
        self.lands(at);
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
        self.lands_again(at + 2.0);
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
    screen.lands_again(70.0);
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
    screen.lands_again(70.0);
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
        .lands(1, ((10.0, 20.0), screen.now), false, None, false, None);
    screen.wait(60);
    screen.selects(0..0);
    assert_eq!(screen.lifts(), Menu::Hide);
    screen.wait(1000);
    let other = Selected {
        input: "subject",
        range: 0..0,
    };
    screen.touches.lands(
        1,
        ((10.0, 60.0), screen.now),
        false,
        Some(other),
        false,
        None,
    );
    screen.wait(60);
    screen.selects(0..0);
    assert_eq!(screen.lifts(), Menu::Hide);
}

/// A finger that is held brings the focus to the text, and may find the cursor
/// where that was before. A tap does so without a menu.
#[test]
fn a_held_finger_that_brings_the_focus_may_open_the_menu() {
    let is_gone = |_: &&str| false;
    let mut screen = Screen::new(0..0);
    let mut comes_and_goes = |ms: u64, cursor: usize, is_empty: bool| {
        let line = || Selected {
            input: "line",
            range: cursor..cursor,
        };
        let other = || Selected {
            input: "subject",
            range: 0..0,
        };
        let (at, touches) = (((70.0, 20.0), screen.now), &mut screen.touches);
        touches.lands(1, at, false, Some(other()), false, None);
        screen.wait(ms);
        if screen.touches.begins_to_hold(screen.now) {
            screen.touches.begins_with(Some(other()));
        }
        screen.touches.leaves_text(other(), is_gone);
        screen.touches.comes_to_text("line", is_empty);
        screen.selects(cursor..cursor);
        let menu = screen.lifts();
        screen.touches.leaves_text(line(), is_gone);
        screen.touches.comes_to_text("subject", false);
        screen.wait(1000);
        menu
    };
    assert_eq!(comes_and_goes(60, 0, true), Menu::Hide, "a tap");
    assert_eq!(comes_and_goes(500, 0, true), AFTER_A_WAIT, "it is empty");
    assert_eq!(comes_and_goes(500, 7, false), Menu::Hide, "text came");
    assert_eq!(comes_and_goes(500, 7, false), AFTER_A_WAIT, "as before");
    assert_eq!(comes_and_goes(60, 7, false), Menu::Hide, "a tap there");
    assert_eq!(comes_and_goes(500, 9, false), Menu::Hide, "elsewhere");
}

/// The keyboard may correct a word in the text that the focus leaves for that.
/// It is offered there again, away from the finger.
#[test]
fn a_word_corrected_elsewhere_leaves_the_menu_alone() {
    for (corrected, menu) in [("subject", AFTER_A_WAIT), ("line", Menu::Hide)] {
        let mut screen = Screen::new(0..0);
        screen.lands(70.0);
        screen.wait(500);
        assert!(screen.touches.begins_to_hold(screen.now));
        screen.touches.word_is_corrected(corrected, screen.now);
        screen.touches.comes_to_text("line", true);
        screen.selects(0..0);
        screen.wait(300);
        assert_eq!(screen.lifts(), menu, "in {corrected}");
    }
}

/// Nobody knows where the cursor was in a text that never had the focus. A text
/// that is gone is forgotten.
#[test]
fn a_text_that_never_had_the_focus_has_no_menu_for_a_held_finger() {
    let line = |at| Selected {
        input: "line",
        range: at..at,
    };
    let other = Selected {
        input: "subject",
        range: 0..0,
    };
    for (was_there, is_gone) in [(false, false), (true, false), (true, true)] {
        let mut screen = Screen::new(3..3);
        if was_there {
            screen.touches.leaves_text(line(3), |_| false);
        }
        screen
            .touches
            .leaves_text(other.clone(), |input| is_gone && *input == "line");
        screen.lands(30.0);
        screen.wait(500);
        assert!(screen.touches.begins_to_hold(screen.now));
        screen.touches.begins_with(None);
        screen.touches.comes_to_text("line", false);
        screen.selects(3..3);
        let before = screen.touches.held().unwrap().before.clone();
        let knows = was_there && !is_gone;
        assert_eq!(before, knows.then(|| line(3)));
        assert_eq!(screen.lifts() == AFTER_A_WAIT, knows);
    }
}

#[test]
fn two_fingers_and_a_cancelled_one_leave_the_menu_alone() {
    let mut screen = Screen::new(6..6);
    screen.lands(60.0);
    let selected = screen.selected();
    screen
        .touches
        .lands(2, ((90.0, 20.0), screen.now), false, selected, false, None);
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
    screen.wait(1000);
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
    screen.lands_again(70.0);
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
    screen.taps_again = true;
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

/// An application beside this one had the keyboard. The next tap is one as any
/// other, and so is a finger that is held.
#[test]
fn a_tap_that_brings_the_keyboard_back_has_no_menu() {
    for selected in [6..6, 6..10] {
        let mut screen = Screen::new(selected.clone());
        let mut comes_back = |ms| {
            screen.lands(70.0);
            screen.touches.brings_keyboard();
            screen.wait(ms);
            screen.selects(selected.clone());
            let menu = screen.lifts();
            screen.wait(1000);
            menu
        };
        assert_eq!(comes_back(60), Menu::Hide, "{selected:?}");
        assert!(matches!(comes_back(600), Menu::Show { .. }), "held");
        assert_eq!(comes_back(60), Menu::Hide, "{selected:?} again");
        let next = screen.tap(70.0, selected.clone());
        assert!(matches!(next, Menu::Show { .. }), "the next: {next:?}");
    }
}

/// The second of two taps selects the word, whoever had the keyboard before.
#[test]
fn two_taps_that_bring_the_keyboard_back_open_the_menu() {
    let mut screen = Screen::new(6..6);
    screen.lands(70.0);
    screen.touches.brings_keyboard();
    screen.wait(60);
    screen.selects(6..6);
    assert_eq!(screen.lifts(), Menu::Hide);
    screen.wait(140);
    screen.lands_again(70.0);
    screen.selects(6..10);
    screen.wait(60);
    assert_eq!(screen.lifts(), SOON);
}

/// A tap at the cursor is one on the misspelled word before it, too, for which
/// the app opens its corrections a moment later.
#[test]
fn a_tap_that_the_app_answers_keeps_the_menu_away() {
    let mut screen = Screen::new(9..9);
    for (answers, menu) in [(true, Menu::Hide), (false, AFTER_A_WAIT)] {
        screen.lands(80.0);
        screen.wait(90);
        screen.selects(9..9);
        if answers {
            screen.touches.tap_is_answered();
        }
        assert_eq!(screen.lifts(), menu);
        screen.wait(1000);
    }
}

/// The keyboard corrects the word that was typed last as the finger lifts, and
/// the cursor is somewhere else after that. iOS then offers there what was
/// typed, where the menu would be.
#[test]
fn a_correction_at_a_tap_keeps_the_menu_away() {
    let mut screen = Screen::new(14..14);
    screen.lands(120.0);
    screen.wait(60);
    screen.touches.word_is_corrected("line", screen.now);
    screen.selects(16..16);
    screen.touches.begins_with(screen.selected());
    assert_eq!(screen.lifts(), Menu::Hide);

    // The second tap has selected as it landed.
    screen.wait(100);
    screen.lands_again(120.0);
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
        screen.touches.word_is_corrected("line", screen.now);
        screen.wait(before_landing);
        screen.lands(160.0);
        if let Some(held) = after_landing {
            screen.wait(held);
            screen.touches.word_is_corrected("line", screen.now);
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

/// The menu of a text at this height, which has come.
fn open_menu(place: i32) -> MenuOf<i32> {
    let mut menu = MenuOf::default();
    menu.is_asked_for(Some(place));
    assert_eq!(menu.looks(Some(place)), Step::Show);
    menu.comes(Some(place));
    menu
}

#[test]
fn a_menu_waits_until_its_text_rests() {
    let mut menu = MenuOf::default();
    assert_eq!(menu.looks(Some(640)), Step::Leave, "nobody asked for it");
    menu.is_asked_for(Some(640));
    // The page around the text scrolls.
    assert_eq!(menu.looks(Some(600)), Step::LookAgain);
    assert_eq!(menu.follows(Some(550), true), Step::Leave);
    assert_eq!(menu.looks(Some(500)), Step::LookAgain);
    assert_eq!(menu.looks(Some(500)), Step::Show);
    assert_eq!(menu.looks(Some(500)), Step::Leave, "it has come");
}

#[test]
fn a_menu_waits_for_a_text_that_the_keyboard_covers() {
    // Before it has come, or as it has just done so.
    let mut asked = MenuOf::default();
    asked.is_asked_for(Some(640));
    assert_eq!(asked.looks(None), Step::Leave);
    let mut open = open_menu(640);
    assert_eq!(open.follows(None, false), Step::Dismiss);
    open.goes();
    for mut menu in [asked, open] {
        assert_eq!(menu.follows(None, false), Step::Leave, "still covered");
        assert_eq!(menu.follows(Some(500), false), Step::LookAgain);
        assert_eq!(menu.follows(Some(490), true), Step::Leave);
        assert_eq!(menu.looks(Some(490)), Step::LookAgain);
        assert_eq!(menu.looks(Some(490)), Step::Show);
    }
}

#[test]
fn a_menu_waits_until_the_keyboard_rests() {
    // The keyboard gets to the text only later, and the page scrolls once it has.
    let mut menu = MenuOf::default();
    menu.is_asked_for(Some((640, 852)));
    assert_eq!(menu.looks(Some((640, 700))), Step::LookAgain);
    assert_eq!(menu.looks(None), Step::Leave);
    assert_eq!(menu.follows(Some((500, 517)), false), Step::LookAgain);
    assert_eq!(menu.looks(Some((500, 517))), Step::Show);
}

#[test]
fn a_menu_that_is_asked_for_again_comes_again() {
    let mut menu = open_menu(640);
    menu.is_asked_for(Some(640));
    assert_eq!(menu.follows(Some(630), true), Step::Leave);
    assert_eq!(menu.looks(Some(640)), Step::Show);
    // The one before goes for it.
    menu.goes();
    menu.comes(Some(640));
    assert_eq!(menu.follows(Some(630), false), Step::Move);
}

#[test]
fn an_open_menu_goes_along_with_its_text() {
    let mut menu = open_menu(640);
    assert_eq!(menu.follows(Some(640), false), Step::Leave);
    assert_eq!(menu.follows(Some(630), false), Step::Move);
    assert_eq!(menu.place, Some(630));
    assert_eq!(menu.follows(Some(630), false), Step::Leave);
}

#[test]
fn a_menu_that_has_to_go_stays_away() {
    let mut covered = open_menu(640);
    assert_eq!(covered.follows(None, false), Step::Dismiss);
    assert!(!covered.has_to_go(), "it isn't open any more");
    let mut open = open_menu(640);
    assert!(open.has_to_go());
    let mut due = MenuOf::default();
    due.is_asked_for(Some(640));
    assert!(due.is_taken_back() && !due.is_taken_back());
    // iOS puts it away itself, as for an entry that somebody chooses.
    let mut chosen = open_menu(640);
    chosen.goes();
    for mut menu in [covered, open, due, chosen] {
        assert!(!menu.is_wanted());
        assert_eq!(menu.looks(Some(640)), Step::Leave);
        assert_eq!(menu.follows(Some(600), false), Step::Leave);
    }
}
