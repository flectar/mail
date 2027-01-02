//! The scroll view of the looks that draw their own scroll bars
//! (ui/components/scroll-view.slint), driven by mouse and finger without a
//! display server. The Windows-style look's bar has a button at each end and
//! comes into view under a mouse, and the Apple-style look's leaves a press to
//! the content while it is hidden. Both page towards a press beside the thumb
//! or go to it, as the user has it in the system, and take room of their own
//! where the system always shows them. The bar over a list is driven in the
//! default look too, and so is a list that a finger stops.
use i_slint_core::animations::Instant;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{AutoBool, Flickable};
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

mod windows {
    slint::slint! {
        #[edition = "1.19"]
        #[library_path(look) = "ui/looks/windows"]
        import { MotionSettings } from "../ui/design-system.slint";
        import { ScrollView } from "../ui/scroll-view.slint";
        export { ScrollBars } from "../ui/look-host.slint";

        export component Scrolling inherits Window {
            in-out property <length> tall: 2000px;
            out property <length> place: view.content-y;
            out property <length> room: view.visible-width;
            out property <int> taps;
            width: 300px;
            height: 400px;
            init => { MotionSettings.enabled = false; }

            public function glide-to(y: length) {
                view.scroll-to({ x: 0px, y: y }, ScrollBehavior.smooth);
            }

            view := ScrollView {
                content-width: self.visible-width;
                content-height: root.tall;

                TouchArea {
                    width: view.visible-width;
                    height: root.tall;
                    clicked => { root.taps += 1; }
                }
            }
        }
    }
}

mod apple {
    slint::slint! {
        #[edition = "1.19"]
        #[library_path(look) = "ui/looks/apple"]
        import { MotionSettings } from "../ui/design-system.slint";
        import { ListView, ScrollView } from "../ui/scroll-view.slint";
        export { ScrollBars } from "../ui/look-host.slint";

        export component Scrolling inherits Window {
            in-out property <length> tall: 2000px;
            out property <length> place: view.content-y;
            out property <length> room: view.visible-width;
            out property <int> taps;
            width: 300px;
            height: 400px;
            init => { MotionSettings.enabled = false; }

            public function glide-to(y: length) {
                view.scroll-to({ x: 0px, y: y }, ScrollBehavior.smooth);
            }

            view := ScrollView {
                content-width: self.visible-width;
                content-height: root.tall;

                TouchArea {
                    width: view.visible-width;
                    height: root.tall;
                    clicked => { root.taps += 1; }
                }
            }
        }

        export component Listing inherits Window {
            out property <length> place: list.content-y;
            out property <int> made;
            out property <int> clicks;
            width: 300px;
            height: 400px;
            init => { MotionSettings.enabled = false; }

            public function show-row(row: int) {
                list.ensure-row-visible(row, ScrollBehavior.instant);
            }

            list := ListView {
                for index in 1000 : TouchArea {
                    height: 40px;
                    init => { root.made += 1; }
                    clicked => { root.clicks += 1; }
                }
            }
        }
    }
}

/// A list with its bar over it, as where it reaches under a page's own bars
/// (`ListScrollbar`), in each look. A row counts the swipes across it and the
/// clicks on it, and what is around both holds presses back, as what pulls such
/// a list down does.
macro_rules! overlaid {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                import { ListScrollbar } from "../ui/components/hide-on-scroll.slint";
                import { MotionSettings } from "../ui/design-system.slint";
                import { ListView } from "../ui/scroll-view.slint";

                export component Overlaid inherits Window {
                    in-out property <length> place;
                    out property <int> swipes;
                    in-out property <int> clicks;
                    out property <int> double-clicks;
                    width: 300px;
                    height: 400px;
                    init => { MotionSettings.enabled = false; }

                    // None has an id, as `:=` doesn't get through a macro.
                    SwipeGestureHandler {
                        handle-swipe-right: true;

                        ListView {
                            vertical-scrollbar-policy: always-off;
                            content-y <=> root.place;

                            for index in 50 : Rectangle {
                                height: 40px;

                                SwipeGestureHandler {
                                    handle-swipe-left: true;
                                    swiped => { root.swipes += 1; }

                                    TouchArea {
                                        clicked => { root.clicks += 1; }
                                        double-clicked => { root.double-clicks += 1; }
                                    }
                                }
                            }
                        }
                        ListScrollbar {
                            x: root.width - self.width;
                            height: root.height;
                            list-content-height: 2000px;
                            list-visible-height: root.height;
                            content-y <=> root.place;
                        }
                    }
                }
            }
        }
    };
}

overlaid!(overlaid_flectar, "ui/looks/flectar");
overlaid!(overlaid_apple, "ui/looks/apple");
overlaid!(overlaid_windows, "ui/looks/windows");
overlaid!(overlaid_material, "ui/looks/material");

/// Where the bar is, 6 px inside the window's right edge.
const BAR: f32 = 294.0;
/// How far the content scrolls: it is 2000 px tall in a view of 400.
const MAXIMUM: f32 = 1600.0;
/// A press beside the thumb scrolls by the view's height less this.
const KEPT: f32 = 10.0;

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

/// A headless window with a clock the test moves, a mouse and a finger.
struct Screen {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Screen {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        Self { window, clock }
    }

    fn show(&self, ui: &impl ComponentHandle) {
        ui.window().set_size(slint::PhysicalSize::new(300, 400));
        ui.show().unwrap();
        self.advance(0);
        self.advance(0);
    }

    fn advance(&self, ms: u64) {
        self.clock.set(self.clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
        let size = self.window.size();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
    }

    fn send(&self, event: WindowEvent) {
        self.window.dispatch_event(event);
        self.advance(0);
    }

    fn mouse(&self, x: f32, y: f32) {
        self.send(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    }

    fn press(&self, x: f32, y: f32) {
        self.mouse(x, y);
        self.send(WindowEvent::PointerPressed {
            position: LogicalPosition::new(x, y),
            button: PointerEventButton::Left,
        });
    }

    fn release(&self, x: f32, y: f32) {
        self.send(WindowEvent::PointerReleased {
            position: LogicalPosition::new(x, y),
            button: PointerEventButton::Left,
        });
    }

    fn wheel(&self, x: f32, y: f32, down: f32) {
        self.mouse(x, y);
        self.send(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(x, y),
            delta_x: 0.0,
            delta_y: -down,
        });
        // A wheel's turn is over, and what it scrolled takes presses again.
        self.advance(300);
    }

    fn finger(&self, x: f32, y: f32, phase: TouchPhase) {
        self.touch(x, y, phase, None);
        self.advance(0);
        self.advance(16);
    }

    /// A finger that came at `time`, with no frame after it.
    fn touch(&self, x: f32, y: f32, phase: TouchPhase, time: Option<Duration>) {
        self.window
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(x, y),
                phase,
                event_time: time.map(Into::into),
                history: Default::default(),
            }));
    }
}

#[track_caller]
fn near(is: f32, wanted: f32, what: &str) {
    assert!(
        (is - wanted).abs() < 0.05,
        "{what}: {is} instead of {wanted}"
    );
}

fn on_windows() -> (Screen, windows::Scrolling) {
    let screen = Screen::new();
    let ui = windows::Scrolling::new().unwrap();
    screen.show(&ui);
    (screen, ui)
}

fn on_a_mac() -> (Screen, apple::Scrolling) {
    let screen = Screen::new();
    let ui = apple::Scrolling::new().unwrap();
    screen.show(&ui);
    (screen, ui)
}

#[test]
fn an_arrow_scrolls_by_a_step_and_goes_on_while_it_is_held() {
    let (screen, ui) = on_windows();
    screen.press(BAR, 394.0);
    near(ui.get_place(), -16.0, "one step down");
    screen.advance(200);
    near(ui.get_place(), -16.0, "it waits before the next");
    screen.advance(50);
    near(ui.get_place(), -32.0, "the second step after 250 ms");
    screen.advance(50);
    near(ui.get_place(), -48.0, "and one every 50 ms from then on");
    screen.advance(50);
    near(ui.get_place(), -64.0, "while it is held");
    screen.release(BAR, 394.0);
    screen.advance(500);
    near(ui.get_place(), -64.0, "and not after that");

    screen.press(BAR, 6.0);
    screen.release(BAR, 6.0);
    near(ui.get_place(), -48.0, "the upper arrow goes back");
    assert_eq!(ui.get_taps(), 0, "the content hears of none of it");
}

/// As a page does whose tab is tapped again.
#[test]
fn a_page_glides_to_where_it_is_sent() {
    let (screen, ui) = on_a_mac();
    ui.invoke_glide_to(1000.0);
    screen.advance(0);
    screen.advance(50);
    let place = ui.get_place();
    assert!(
        place < -1.0 && place > -999.0,
        "it is on its way at {place}"
    );
    for _ in 0..100 {
        screen.advance(16);
    }
    near(ui.get_place(), -1000.0, "there");
    ui.invoke_glide_to(0.0);
    for _ in 0..100 {
        screen.advance(16);
    }
    near(ui.get_place(), 0.0, "and back at the top");
    // Also while it still glides from a flick.
    flick(&screen);
    let place = ui.get_place();
    screen.advance(16);
    assert!(ui.get_place() < place - 5.0, "it glides");
    ui.invoke_glide_to(0.0);
    for _ in 0..200 {
        screen.advance(16);
    }
    near(ui.get_place(), 0.0, "at the top after a glide");
}

#[test]
fn a_press_beside_the_thumb_pages_until_the_thumb_is_there() {
    let (screen, ui) = on_windows();
    let page = 400.0 - KEPT;
    screen.press(BAR, 300.0);
    near(ui.get_place(), -page, "a page at once");
    screen.advance(500);
    near(
        ui.get_place(),
        -2.0 * page,
        "the next one after half a second",
    );
    screen.advance(50);
    near(ui.get_place(), -3.0 * page, "and then the third");
    for _ in 0..4 {
        screen.advance(50);
    }
    near(
        ui.get_place(),
        -3.0 * page,
        "the thumb is under the pointer",
    );
    screen.release(BAR, 300.0);

    screen.press(BAR, 20.0);
    near(ui.get_place(), -2.0 * page, "above the thumb it goes back");
    screen.release(BAR, 20.0);
    assert_eq!(ui.get_taps(), 0);
}

#[test]
fn the_thumb_follows_the_pointer_that_took_it() {
    let (screen, ui) = on_windows();
    // Between the two buttons of 12 px the thumb takes the view's share of
    // the content, a fifth, and the rest of the track is the way it has.
    let way = (400.0 - 2.0 * 12.0) * 0.8;
    screen.press(BAR, 50.0);
    near(ui.get_place(), 0.0, "taking it scrolls nothing");
    screen.mouse(BAR, 100.0);
    near(ui.get_place(), -50.0 * MAXIMUM / way, "50 px on");
    // Away from the bar as well, and no further than the end.
    screen.mouse(120.0, 900.0);
    near(ui.get_place(), -MAXIMUM, "at the end");
    screen.release(120.0, 900.0);
    screen.mouse(BAR, 200.0);
    near(
        ui.get_place(),
        -MAXIMUM,
        "a pointer without a button is no drag",
    );
}

#[test]
fn bars_that_always_show_have_room_of_their_own() {
    let (screen, ui) = on_windows();
    near(
        ui.get_room(),
        300.0,
        "a bar that hides lies over the content",
    );
    ui.global::<windows::ScrollBars>().set_always_shown(true);
    screen.advance(0);
    screen.advance(0);
    near(ui.get_room(), 288.0, "one that stays is beside it");
    ui.set_tall(300.0);
    screen.advance(0);
    screen.advance(0);
    near(ui.get_room(), 300.0, "and there is none without need");
}

/// Slint brings a page back that is scrolled past its end, but not one whose place is
/// linked with something else's, as with its bar's.
macro_rules! a_page_that_gets_shorter {
    ($($name:ident: $on:ident),*) => {$(
        #[test]
        fn $name() {
            let (screen, ui) = $on();
            screen.wheel(100.0, 100.0, 5000.0);
            near(ui.get_place(), -MAXIMUM, "at the end");
            for (tall, end) in [(600.0, -200.0), (300.0, 0.0)] {
                ui.set_tall(tall);
                screen.advance(0);
                screen.advance(0);
                near(ui.get_place(), end, "and at the new one");
            }
        }
    )*};
}

a_page_that_gets_shorter!(
    a_page_that_gets_shorter_shows_its_end: on_a_mac,
    a_page_that_gets_shorter_shows_its_end_on_windows: on_windows
);

#[test]
fn a_hidden_bar_leaves_the_press_to_the_content() {
    let (screen, ui) = on_a_mac();
    screen.press(BAR, 300.0);
    screen.release(BAR, 300.0);
    assert_eq!(ui.get_taps(), 1, "nothing shows there yet");
    near(ui.get_place(), 0.0, "and nothing scrolls");

    screen.wheel(100.0, 100.0, 60.0);
    let place = ui.get_place();
    assert!(place < 0.0, "the wheel scrolled");
    screen.press(BAR, 300.0);
    screen.release(BAR, 300.0);
    near(
        ui.get_place(),
        place - 400.0 + KEPT,
        "the bar shows and pages",
    );
    assert_eq!(ui.get_taps(), 1, "so the content isn't pressed");

    // It is gone half a second after the pointer has left it.
    screen.mouse(100.0, 100.0);
    screen.advance(600);
    let place = ui.get_place();
    screen.press(BAR, 300.0);
    screen.release(BAR, 300.0);
    assert_eq!(ui.get_taps(), 2);
    near(ui.get_place(), place, "nothing scrolls again");
}

/// Where a step of the wheel is one screen at a time, it arrives as the height
/// of the window, or more.
#[test]
fn a_step_of_the_wheel_over_the_bar_is_never_more_than_a_page() {
    let (screen, ui) = on_windows();
    ui.global::<windows::ScrollBars>().set_always_shown(true);
    screen.advance(0);
    screen.advance(0);
    screen.wheel(BAR, 200.0, 100.0);
    near(ui.get_place(), -100.0, "a step of three lines");
    screen.wheel(BAR, 200.0, 900.0);
    near(ui.get_place(), -500.0, "and one of a page");
}

#[test]
fn a_press_goes_to_its_place_where_the_user_has_it_so() {
    let (screen, ui) = on_a_mac();
    ui.global::<apple::ScrollBars>().set_press_jumps(true);
    ui.global::<apple::ScrollBars>().set_always_shown(true);
    screen.advance(0);
    screen.advance(0);
    near(ui.get_room(), 283.0, "the bar has its room");
    // The track ends 3 px inside the view, and the thumb's middle goes to
    // the pointer.
    let track = 400.0 - 2.0 * 3.0;
    let thumb = track * 0.2;
    let place = |at: f32| -(at - 3.0 - thumb / 2.0) * MAXIMUM / (track - thumb);
    screen.press(BAR, 300.0);
    near(ui.get_place(), place(300.0), "where it was pressed");
    screen.mouse(BAR, 200.0);
    near(
        ui.get_place(),
        place(200.0),
        "and it stays under the pointer",
    );
    screen.release(BAR, 200.0);
}

#[test]
fn a_finger_scrolls_the_content_also_over_the_bar() {
    let (screen, ui) = on_a_mac();
    screen.wheel(100.0, 100.0, 60.0);
    let place = ui.get_place();
    screen.finger(BAR, 300.0, TouchPhase::Started);
    for y in [280.0, 260.0, 240.0, 220.0, 200.0] {
        screen.finger(BAR, y, TouchPhase::Moved);
    }
    let moved = place - ui.get_place();
    assert!(
        (60.0..=100.0).contains(&moved),
        "the content goes with the finger, by {moved} of its 100 px"
    );
    screen.finger(BAR, 200.0, TouchPhase::Ended);
}

/// The bar over a list is there for a mouse. A finger that comes down on it
/// swipes the row under it or scrolls the list.
macro_rules! a_finger_on_the_bar_over_a_list {
    ($($name:ident: $look:ident),*) => {$(
        #[test]
        fn $name() {
            let screen = Screen::new();
            let ui = $look::Overlaid::new().unwrap();
            screen.show(&ui);
            // The bar is in view after that.
            screen.wheel(100.0, 100.0, 60.0);
            let place = ui.get_place();
            assert!(place < 0.0, "the wheel scrolled the list");

            screen.finger(BAR, 300.0, TouchPhase::Started);
            for x in [280.0, 260.0, 220.0, 180.0] {
                screen.finger(x, 300.0, TouchPhase::Moved);
            }
            screen.finger(180.0, 300.0, TouchPhase::Ended);
            assert_eq!(ui.get_swipes(), 1, "the row under the bar");
            near(ui.get_place(), place, "and the list stays");

            screen.finger(BAR, 300.0, TouchPhase::Started);
            for y in [280.0, 260.0, 240.0, 220.0, 200.0] {
                screen.finger(BAR, y, TouchPhase::Moved);
            }
            let moved = place - ui.get_place();
            assert!(
                (60.0..=100.0).contains(&moved),
                "the list goes with the finger, by {moved} of its 100 px"
            );
            screen.finger(BAR, 200.0, TouchPhase::Cancelled);
            assert_eq!(ui.get_swipes(), 1);

            // A mouse can have the bar half a second later. The thumb is a
            // fifth of it and still near its start, and the press is held
            // back for a moment too.
            screen.advance(500);
            screen.wheel(100.0, 100.0, 60.0);
            let place = ui.get_place();
            screen.press(BAR, 100.0);
            screen.advance(100);
            screen.mouse(BAR, 200.0);
            screen.release(BAR, 200.0);
            assert!(
                ui.get_place() < place - 300.0,
                "a mouse took the list from {place} to {}",
                ui.get_place()
            );
        }
    )*};
}

a_finger_on_the_bar_over_a_list!(
    a_finger_on_the_bar_over_a_list: overlaid_flectar,
    a_finger_on_the_bar_over_a_list_on_an_iphone: overlaid_apple,
    a_finger_on_the_bar_over_a_list_on_windows: overlaid_windows,
    a_finger_on_the_bar_over_a_list_on_android: overlaid_material
);

/// Material's bars show while the content moves and a moment longer. A finger
/// can take the thumb until they have gone.
#[test]
fn a_finger_takes_the_thumb_on_android() {
    let screen = Screen::new();
    let ui = overlaid_material::Overlaid::new().unwrap();
    screen.show(&ui);
    let drag = || {
        let place = ui.get_place();
        screen.finger(BAR, 120.0, TouchPhase::Started);
        for y in [100.0, 90.0, 80.0] {
            screen.finger(BAR, y, TouchPhase::Moved);
        }
        screen.finger(BAR, 80.0, TouchPhase::Ended);
        ui.get_place() - place
    };
    screen.wheel(100.0, 100.0, 300.0);
    // The track ends 2 px inside the view, and the thumb is a fifth of it.
    let track = 400.0 - 2.0 * 2.0;
    near(
        drag(),
        40.0 * MAXIMUM / (track * 0.8),
        "the thumb stays under the finger",
    );
    screen.advance(500);
    let moved = drag();
    assert!(moved < -20.0, "the list goes with the finger, by {moved}");
}

/// Nor does one bring out a bar that isn't there, by its first small moves.
#[test]
fn a_finger_leaves_a_hidden_bar_alone_on_android() {
    let screen = Screen::new();
    let ui = overlaid_material::Overlaid::new().unwrap();
    screen.show(&ui);
    screen.finger(BAR, 70.0, TouchPhase::Started);
    for y in [66.0, 50.0, 30.0, 10.0] {
        screen.finger(BAR, y, TouchPhase::Moved);
    }
    assert!(
        ui.get_place() < -20.0,
        "the list goes with the finger, to {}",
        ui.get_place()
    );
    screen.finger(BAR, 10.0, TouchPhase::Ended);
}

/// Flicks the list and lets go. It glides on for more than half a second.
fn flick(screen: &Screen) {
    screen.finger(100.0, 300.0, TouchPhase::Started);
    for y in [280.0, 250.0, 215.0, 180.0] {
        screen.finger(100.0, y, TouchPhase::Moved);
    }
    screen.finger(100.0, 180.0, TouchPhase::Ended);
    screen.advance(50);
}

fn tap(screen: &Screen) {
    screen.finger(100.0, 200.0, TouchPhase::Started);
    screen.finger(100.0, 200.0, TouchPhase::Ended);
}

/// A finger that comes down on a gliding list stops it, and does nothing to the
/// row that happens to be there, as on phones.
macro_rules! a_finger_stops_a_gliding_list {
    ($($name:ident: $look:ident),*) => {$(
        #[test]
        fn $name() {
            let screen = Screen::new();
            let ui = $look::Overlaid::new().unwrap();
            screen.show(&ui);
            let stays = |what: &str| {
                let place = ui.get_place();
                screen.advance(100);
                near(ui.get_place(), place, what);
            };

            flick(&screen);
            let start = ui.get_place();
            screen.advance(16);
            let place = ui.get_place();
            assert!(place < start - 5.0, "it glides on");
            tap(&screen);
            near(ui.get_place(), place, "a tap stops it at once");
            stays("a tap stopped it");
            assert_eq!(ui.get_clicks(), 0, "and clicked nothing");
            tap(&screen);
            assert_eq!(ui.get_clicks(), 1, "the next one clicks a row");
            assert_eq!(ui.get_double_clicks(), 0, "and is the first of two");
            tap(&screen);
            assert_eq!((ui.get_clicks(), ui.get_double_clicks()), (2, 1));
            ui.set_clicks(1);

            // One that stays on it, and then moves, takes the list along.
            flick(&screen);
            let place = ui.get_place();
            screen.finger(100.0, 200.0, TouchPhase::Started);
            screen.advance(700);
            near(ui.get_place(), place, "a finger rests on it");
            screen.finger(100.0, 204.0, TouchPhase::Moved);
            near(ui.get_place(), place + 4.0, "from its first small move");
            screen.finger(100.0, 204.0, TouchPhase::Ended);
            assert_eq!(ui.get_clicks(), 1);

            // A list that has come to rest has nothing to stop.
            ui.set_place(0.0);
            flick(&screen);
            for _ in 0..200 {
                screen.advance(16);
            }
            assert!(ui.get_place() > 1.0 - MAXIMUM, "before its end");
            tap(&screen);
            assert_eq!(ui.get_clicks(), 2, "it is at rest");

            // Where its end cuts the glide short, a finger on its way to stop it still does that.
            let cut_short = || {
                ui.set_place(-MAXIMUM + 150.0);
                flick(&screen);
                near(ui.get_place(), -MAXIMUM, "it is at its end");
            };
            cut_short();
            tap(&screen);
            assert_eq!(ui.get_clicks(), 2, "the finger was on its way");
            tap(&screen);
            assert_eq!(ui.get_clicks(), 3, "the next one clicks a row");
            cut_short();
            let came = screen.clock.get() + Duration::from_millis(100);
            screen.advance(1000);
            screen.touch(100.0, 200.0, TouchPhase::Started, Some(came));
            screen.touch(100.0, 200.0, TouchPhase::Ended, Some(came));
            assert_eq!(ui.get_clicks(), 3, "the app got to it late");
            cut_short();
            screen.advance(300);
            tap(&screen);
            assert_eq!(ui.get_clicks(), 4, "it has been at its end for a while");

            // While the app is busy no frame shows the list, which a finger stops where it was seen.
            ui.set_place(0.0);
            flick(&screen);
            let place = ui.get_place();
            screen.clock.set(screen.clock.get() + Duration::from_secs(5));
            tap(&screen);
            near(ui.get_place(), place, "a tap stopped it there");
            assert_eq!(ui.get_clicks(), 4, "and clicked nothing");
            tap(&screen);
            assert_eq!(ui.get_clicks(), 5, "the next one clicks a row");
            ui.set_place(0.0);
            screen.finger(100.0, 300.0, TouchPhase::Started);
            for y in [280.0, 250.0, 215.0, 180.0] {
                screen.finger(100.0, y, TouchPhase::Moved);
            }
            let place = ui.get_place();
            screen.touch(100.0, 180.0, TouchPhase::Ended, None);
            screen.clock.set(screen.clock.get() + Duration::from_secs(5));
            tap(&screen);
            near(ui.get_place(), place, "it was let go there");
            assert_eq!(ui.get_clicks(), 5, "and no frame showed the glide");

            // A mouse has a wheel to scroll with, and its click is a click.
            ui.set_place(0.0);
            flick(&screen);
            let place = ui.get_place();
            screen.advance(16);
            assert!(ui.get_place() < place - 5.0, "it glides on");
            screen.press(100.0, 200.0);
            screen.release(100.0, 200.0);
            assert_eq!(ui.get_clicks(), 6);
        }
    )*};
}

a_finger_stops_a_gliding_list!(
    a_finger_stops_a_gliding_list: overlaid_flectar,
    a_finger_stops_a_gliding_list_on_an_iphone: overlaid_apple,
    a_finger_stops_a_gliding_list_on_windows: overlaid_windows,
    a_finger_stops_a_gliding_list_on_android: overlaid_material
);

/// A swipe that a busy app gets to a second later still scrolls, also when the
/// row under the finger has its press already. When the finger moved is what
/// counts.
#[test]
fn a_swipe_scrolls_when_a_busy_app_gets_to_it() {
    let screen = Screen::new();
    let ui = overlaid_material::Overlaid::new().unwrap();
    screen.show(&ui);
    // Where the list goes with a finger that rests on a row before it swipes,
    // while the app is busy for as long as `late` says.
    let swipe = |rest: u64, late: u64| {
        let came = screen.clock.get();
        let touch = |ms, y, phase| {
            screen.touch(100.0, y, phase, Some(came + Duration::from_millis(ms)));
        };
        touch(0, 300.0, TouchPhase::Started);
        for _ in 0..rest / 16 {
            screen.advance(16);
        }
        // As on a phone, what the finger did meanwhile comes before the timers.
        let now = screen.clock.get() + Duration::from_millis(late);
        screen.clock.set(now);
        i_slint_core::animations::update_animations(Instant::from_millis(now.as_millis() as u64));
        touch(rest + 16, 280.0, TouchPhase::Moved);
        touch(rest + 32, 250.0, TouchPhase::Moved);
        touch(rest + 48, 200.0, TouchPhase::Moved);
        touch(rest + 56, 200.0, TouchPhase::Ended);
        let place = ui.get_place();
        // Its glide ends before it is back at its top.
        for _ in 0..200 {
            screen.advance(16);
        }
        ui.set_place(0.0);
        screen.advance(16);
        place
    };
    let place = swipe(400, 1000);
    assert!(place < -80.0, "the list went along, to {place}");
    near(
        swipe(608, 0),
        0.0,
        "the row has kept a finger held that long",
    );
    assert_eq!(ui.get_clicks(), 0);
}

/// An iPhone's page goes past its top and springs back. A tap counts by then, as
/// in its own apps.
#[test]
fn a_tap_counts_while_a_page_springs_back() {
    let (screen, ui) = on_a_mac();
    ItemRc::new_root(WindowInner::from_pub(ui.window()).component()).visit_descendants(|item| {
        if let Some(page) = item.downcast::<Flickable>() {
            page.as_pin_ref().set_physics(AutoBool::On, AutoBool::On);
        }
        ControlFlow::<()>::Continue(())
    });

    screen.finger(100.0, 100.0, TouchPhase::Started);
    for y in [120.0, 160.0, 220.0, 280.0] {
        screen.finger(100.0, y, TouchPhase::Moved);
    }
    screen.advance(100);
    screen.finger(100.0, 280.0, TouchPhase::Ended);
    let place = ui.get_place();
    assert!(place > 20.0, "it was pulled down, by {place}");
    screen.advance(50);
    assert!(ui.get_place() < place - 1.0, "and goes back");
    tap(&screen);
    assert_eq!(ui.get_taps(), 1);
    for _ in 0..200 {
        screen.advance(16);
    }
    near(ui.get_place(), 0.0, "it is back at its top");

    flick(&screen);
    let place = ui.get_place();
    screen.advance(16);
    assert!(ui.get_place() < place - 5.0, "it glides on");
    tap(&screen);
    assert_eq!(ui.get_taps(), 1, "a tap stopped it");
}

#[test]
fn a_list_makes_only_the_rows_that_show() {
    let screen = Screen::new();
    let ui = apple::Listing::new().unwrap();
    screen.show(&ui);
    let made = ui.get_made();
    assert!((10..40).contains(&made), "{made} rows for a view of ten");
    ui.invoke_show_row(500);
    screen.advance(0);
    screen.advance(0);
    let top = -ui.get_place();
    assert!(
        top <= 500.0 * 40.0 && top + 400.0 >= 501.0 * 40.0,
        "row 500 shows from {top} on"
    );
    let more = ui.get_made() - made;
    assert!(more < 40, "{more} more rows to get there");
}
