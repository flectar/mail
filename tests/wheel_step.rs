//! How far a step of the mouse wheel scrolls: what the system's setting comes
//! to in pixels (patches/slint-winit, 0026), and that it is never more than
//! what the list shows (patches/slint-core, 0024). And how far a swipe on a
//! touchpad scrolls under Wayland (patches/slint-winit, 0030)
//! and glides on (patches/slint-core, 0032).

use std::rc::Rc;
use std::time::Duration;

use i_slint_core::api::LogicalPosition;
use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::lengths::LogicalPoint;
#[cfg(linux_desktop)]
use i_slint_core::window::WindowInner;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, PlatformError};

#[path = "../crates/i-slint-backend-winit/wheel_step.rs"]
mod wheel_step;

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

slint::slint! {
    #[edition = "1.19"]
    export component Scrolling inherits Window {
        width: 200px;
        height: 300px;
        out property <length> place: flickable.content-y;
        flickable := Flickable {
            y: 100px;
            height: 150px;
            content-height: 3000px;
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
#[test]
fn a_swipe_on_a_touchpad_glides_a_quarter_of_its_speed() {
    let screen = Screen::new();
    // 2000 pixels a second
    screen.scroll(0.0, TouchPhase::Started);
    for _ in 0..10 {
        screen.wait(10);
        screen.scroll(-20.0, TouchPhase::Moved);
    }
    // The first 8 pixels tell a swipe from a finger that rests
    let lifted = screen.place();
    assert_eq!(lifted, -192.0);
    screen.wait(10);
    screen.scroll(0.0, TouchPhase::Ended);

    // The glide starts at the speed of the swipe
    screen.wait(10);
    let first = lifted - screen.place();
    assert!(
        (18.0..=20.0).contains(&first),
        "{first} pixels in the first 10 ms"
    );
    screen.rest();
    assert_eq!(screen.place(), lifted - 500.0);

    // Fingers that rest before they lift don't send it on
    screen.scroll(0.0, TouchPhase::Started);
    screen.wait(10);
    screen.scroll(-28.0, TouchPhase::Moved);
    screen.wait(200);
    screen.scroll(0.0, TouchPhase::Ended);
    screen.rest();
    assert_eq!(screen.place(), lifted - 520.0);
}

#[cfg(linux_desktop)]
#[test]
fn a_swipe_that_waited_for_a_busy_app_glides_as_far() {
    let screen = Screen::new();
    let window = WindowInner::from_pub(screen.window.window());
    // 2000 pixels a second again, but it all gets here at once
    let at = |ms, delta_y, phase| {
        window.set_scroll_time(Some(Duration::from_millis(ms).into()));
        screen.scroll(delta_y, phase);
    };
    at(0, 0.0, TouchPhase::Started);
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
