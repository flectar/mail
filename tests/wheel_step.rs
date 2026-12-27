//! How far a step of the mouse wheel scrolls: what the system's setting comes
//! to in pixels (patches/slint-winit, 0026), and that it is never more than
//! what the list shows (patches/slint-core, 0024). And how far a swipe on a
//! touchpad scrolls under Wayland (patches/slint-winit, 0030)
//! and glides on (patches/slint-core, 0032).

use std::rc::Rc;
use std::time::Duration;

use i_slint_core::api::LogicalPosition;
use i_slint_core::input::{BackendMouseEvent, SwipeGlide, TouchPhase};
use i_slint_core::lengths::LogicalPoint;
#[cfg(linux_desktop)]
use i_slint_core::window::WindowInner;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, PlatformError};

#[path = "../crates/i-slint-backend-winit/wheel_step.rs"]
mod wheel_step;

#[path = "../crates/i-slint-backend-winit/swipe_clock.rs"]
mod swipe_clock;

// winit's own `TouchPhase` has the same phases as Slint's, which it finds here.
#[path = "../crates/winit/src/platform_impl/linux/wayland/seat/pointer/phase.rs"]
mod phase;

use phase::scroll_phase;
use swipe_clock::SwipeClock;
use wheel_step::WheelStep;

#[test]
fn three_lines_are_a_hundred_pixels() {
    let step = WheelStep::default();
    assert_eq!(step.distance(1.0, 800.0).round(), 100.0);
    assert_eq!(step.distance(-2.0, 800.0).round(), -200.0);
    // A wheel with finer steps sends parts of one.
    assert_eq!(step.distance(0.25, 800.0).round(), 25.0);
}

#[test]
fn the_systems_number_of_lines_counts() {
    assert_eq!(WheelStep::Lines(6).distance(1.0, 800.0).round(), 200.0);
    assert_eq!(WheelStep::Lines(0).distance(1.0, 800.0), 0.0);
    assert_eq!(WheelStep::Page.distance(-1.0, 800.0), -800.0);
}

#[test]
fn a_touchpad_goes_as_far_as_in_other_apps() {
    // GTK 4, whatever the number of lines
    assert_eq!(WheelStep::default().touchpad_scale(false), 2.5);
    assert_eq!(WheelStep::Lines(5).touchpad_scale(false), 2.5);
    // Qt, by the number of lines set in KDE
    assert_eq!(WheelStep::default().touchpad_scale(true), 6.0);
    assert_eq!(WheelStep::Lines(5).touchpad_scale(true), 10.0);
}

#[test]
fn a_touchpad_glides_on_as_in_other_apps() {
    assert_eq!(WheelStep::Lines(5).touchpad_glide(false), SwipeGlide::Gtk);
    assert_eq!(
        WheelStep::Lines(5).touchpad_glide(true),
        SwipeGlide::Kirigami { scale: 10.0 }
    );
}

slint::slint! {
    #[edition = "1.19"]
    export component Scrolling inherits Window {
        width: 200px;
        height: 300px;
        out property <length> place: flickable.content-y;
        flickable := Flickable {
            y: 100px;
            height: 150px;
            content-height: 20000px;
        }
    }
}

struct Test {
    window: Rc<MinimalSoftwareWindow>,
    time: Rc<std::cell::Cell<Duration>>,
}

impl Platform for Test {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.time.get()
    }
}

/// The window over which the wheel turns and fingers swipe.
struct Screen {
    ui: Scrolling,
    window: Rc<MinimalSoftwareWindow>,
    time: Rc<std::cell::Cell<Duration>>,
}

impl Screen {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let time = Rc::new(std::cell::Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Test {
            window: window.clone(),
            time: time.clone(),
        }))
        .unwrap();
        let ui = Scrolling::new().unwrap();
        ui.show().unwrap();
        window.set_size(PhysicalSize::new(200, 300));
        Self { ui, window, time }
    }

    fn scroll(&self, delta_y: f32, phase: TouchPhase) {
        let position = LogicalPosition::new(50.0, 150.0);
        self.window
            .dispatch_event(WindowEvent::PointerMoved { position });
        self.window
            .dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel {
                position: LogicalPoint::new(position.x, position.y),
                delta_x: 0.0,
                delta_y,
                phase,
            }));
    }

    fn wait(&self, ms: u64) {
        self.time.set(self.time.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
        self.ui.get_place();
    }

    fn rest(&self) {
        for _ in 0..40 {
            self.wait(16);
        }
        // The next swipe adds nothing to this one any more
        self.wait(5000);
    }

    fn place(&self) -> f32 {
        self.ui.get_place().round()
    }
}

#[test]
fn a_step_is_never_more_than_the_list_shows() {
    let screen = Screen::new();
    let wheel = |delta_y| screen.scroll(delta_y, TouchPhase::Moved);

    wheel(-100.0);
    screen.rest();
    assert_eq!(screen.place(), -100.0);

    // One screen at a time, for which the window's height comes in.
    wheel(WheelStep::Page.distance(-1.0, 300.0));
    screen.rest();
    assert_eq!(screen.place(), -250.0);

    // Two steps in a row go two pages.
    wheel(-300.0);
    wheel(-300.0);
    screen.rest();
    assert_eq!(screen.place(), -550.0);
}

#[cfg(linux_desktop)]
impl Screen {
    fn window(&self) -> &WindowInner {
        WindowInner::from_pub(self.window.window())
    }

    /// A swipe with an event every 10 ms, the first of which starts it. Returns how far the
    /// content has come when the fingers lift and how far it glides on.
    fn swipe(&self, events: u32, delta_y: f32) -> (f32, f32) {
        let start = self.place();
        let lifted = self.swipe_and_lift(events, delta_y);
        self.rest();
        (lifted - start, self.place() - lifted)
    }

    /// The same without waiting for the glide. Returns where the fingers lifted.
    fn swipe_and_lift(&self, events: u32, delta_y: f32) -> f32 {
        self.scroll(delta_y, TouchPhase::Started);
        for _ in 1..events {
            self.wait(10);
            self.scroll(delta_y, TouchPhase::Moved);
        }
        self.wait(10);
        let lifted = self.place();
        self.scroll(0.0, TouchPhase::Ended);
        lifted
    }
}

#[cfg(linux_desktop)]
#[test]
fn a_swipe_on_a_touchpad_glides_as_in_gtk() {
    let screen = Screen::new();
    // A quarter of 2000 pixels a second. The first event and 8 pixels tell a swipe from
    // fingers that rest.
    assert_eq!(screen.swipe(11, -20.0), (-192.0, -500.0));
    // A short flick is as fast
    assert_eq!(screen.swipe(4, -20.0), (-52.0, -500.0));
    assert_eq!(screen.swipe(3, -20.0), (-32.0, -500.0));

    // The glide starts at the speed of the swipe
    screen.scroll(-20.0, TouchPhase::Started);
    for _ in 0..3 {
        screen.wait(10);
        screen.scroll(-20.0, TouchPhase::Moved);
    }
    screen.wait(10);
    screen.scroll(0.0, TouchPhase::Ended);
    let lifted = screen.place();
    screen.wait(10);
    let first = lifted - screen.place();
    assert!(
        (18.0..=20.0).contains(&first),
        "{first} pixels in the first 10 ms"
    );
    screen.rest();

    // Fingers that rest before they lift don't send it on
    screen.scroll(0.0, TouchPhase::Started);
    screen.wait(10);
    screen.scroll(-28.0, TouchPhase::Moved);
    screen.wait(200);
    let lifted = screen.place();
    screen.scroll(0.0, TouchPhase::Ended);
    screen.rest();
    assert_eq!(screen.place(), lifted);
}

#[cfg(linux_desktop)]
fn assert_near(glided: f32, expected: f32, by: f32) {
    let off = (glided - expected).abs();
    assert!(off <= by, "{glided} pixels, not {expected}");
}

/// How far the content glides after a second swipe with `delta_y`, `pause` after one with -20 pixels
/// every 10 ms, which alone glides 500 pixels.
#[cfg(linux_desktop)]
fn second_glide(screen: &Screen, pause: u64, delta_y: f32) -> f32 {
    screen.swipe_and_lift(4, -20.0);
    screen.wait(pause);
    screen.swipe(4, delta_y).1
}

#[cfg(linux_desktop)]
#[test]
fn swipes_one_after_the_other_add_up_as_in_gtk() {
    let screen = Screen::new();
    assert_near(second_glide(&screen, 100, -20.0), -1081.0, 1.5);
    screen.swipe_and_lift(4, -20.0);
    screen.wait(100);
    assert_near(second_glide(&screen, 100, -20.0), -889.0, 1.5);
    // Also when the content has come to rest, which takes longer in GTK
    assert_near(second_glide(&screen, 600, -20.0), -772.0, 1.5);
    // Not the other way, and not one slower than a third of what is left
    assert_near(second_glide(&screen, 100, 20.0), 500.0, 1.5);
    assert_near(second_glide(&screen, 100, -4.0), -100.0, 1.5);

    // Fingers that only stop the content leave nothing for the next swipe
    screen.swipe_and_lift(4, -20.0);
    screen.wait(100);
    screen.scroll(0.0, TouchPhase::Started);
    screen.wait(50);
    screen.scroll(0.0, TouchPhase::Ended);
    screen.wait(50);
    assert_near(screen.swipe(4, -20.0).1, -500.0, 1.5);

    // Nor does a step of the wheel, and the step itself adds nothing
    screen.swipe_and_lift(4, -20.0);
    screen.wait(50);
    screen.scroll(-100.0, TouchPhase::Moved);
    screen.wait(20);
    assert_near(screen.swipe(4, -20.0).1, -500.0, 1.5);
}

#[cfg(linux_desktop)]
#[test]
fn a_swipe_on_a_touchpad_glides_as_in_kirigami_on_kde() {
    let screen = Screen::new();
    let step = WheelStep::default();
    let scale = step.touchpad_scale(true);
    screen.window().set_swipe_glide(step.touchpad_glide(true));
    // By the speed of the fingers in pixels a second
    for (speed, glide) in [(500.0, -78.0), (1000.0, -312.0), (2000.0, -1250.0)] {
        let glided = screen.swipe(4, -speed * scale / 100.0).1;
        assert_near(glided, glide, 1.0);
    }
    // Swipes one after the other don't add up
    let fast = -2000.0 * scale / 100.0;
    screen.swipe_and_lift(4, fast);
    screen.wait(100);
    assert_near(screen.swipe(4, fast).1, -1250.0, 1.0);
    // Whatever the number of lines
    let step = WheelStep::Lines(1);
    screen.window().set_swipe_glide(step.touchpad_glide(true));
    let glided = screen
        .swipe(4, 1000.0 * step.touchpad_scale(true) / 100.0)
        .1;
    assert_near(glided, 312.0, 1.0);
}

#[cfg(linux_desktop)]
#[test]
fn a_swipe_that_waited_for_a_busy_app_glides_as_far() {
    let screen = Screen::new();
    // 2000 pixels a second again, but it all gets here at once
    let at = |ms, delta_y, phase| {
        let time = Duration::from_millis(ms).into();
        screen.window().set_scroll_time(Some(time));
        screen.scroll(delta_y, phase);
    };
    at(0, -20.0, TouchPhase::Started);
    for n in 1..=10 {
        at(10 * n, -20.0, TouchPhase::Moved);
        if n % 3 == 0 {
            screen.wait(1);
        }
    }
    at(110, 0.0, TouchPhase::Ended);
    screen.rest();
    assert_eq!(screen.place(), -692.0);

    // The fingers rested, also if that got here late
    at(1000, 0.0, TouchPhase::Started);
    at(1010, -28.0, TouchPhase::Moved);
    at(1210, 0.0, TouchPhase::Ended);
    screen.rest();
    assert_eq!(screen.place(), -712.0);
}

#[test]
fn the_times_of_a_swipe_count_from_its_start() {
    let clock = SwipeClock::default();
    let ms = Duration::from_millis;
    let now = |time| ms(time).into();
    // The compositor's clock started long before the app's
    assert_eq!(clock.at(ms(90_000), true, now(500)), now(500));
    assert_eq!(clock.at(ms(90_008), false, now(530)), now(508));
    assert_eq!(clock.at(ms(90_016), false, now(530)), now(516));
    // The next swipe starts anew
    assert_eq!(clock.at(ms(95_000), true, now(5_600)), now(5_600));
    assert_eq!(clock.at(ms(95_008), false, now(5_601)), now(5_608));
}

#[test]
fn a_swipe_starts_also_after_the_wheel() {
    let kept = &mut TouchPhase::Ended;
    let mut phase = |stop, wheel| scroll_phase(kept, stop, wheel);
    assert_eq!(phase(false, true), TouchPhase::Moved);
    assert_eq!(phase(false, false), TouchPhase::Started);
    assert_eq!(phase(false, false), TouchPhase::Moved);
    // The wheel turns in the middle of the swipe
    assert_eq!(phase(false, true), TouchPhase::Moved);
    assert_eq!(phase(false, false), TouchPhase::Moved);
    // The swipe ends together with a step of the wheel
    assert_eq!(phase(true, true), TouchPhase::Ended);
    assert_eq!(phase(false, false), TouchPhase::Started);
}
