//! How far a step of the mouse wheel scrolls: what the system's setting comes
//! to in pixels (patches/slint-winit, 0026), and that it is never more than
//! what the list shows (patches/slint-core, 0024).

use std::rc::Rc;
use std::time::Duration;

use i_slint_core::api::LogicalPosition;
use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::lengths::LogicalPoint;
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

#[test]
fn a_step_is_never_more_than_the_list_shows() {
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

    let wheel = |delta_y: f32| {
        let position = LogicalPosition::new(50.0, 150.0);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel {
            position: LogicalPoint::new(position.x, position.y),
            delta_x: 0.0,
            delta_y,
            phase: TouchPhase::Moved,
        }));
    };
    let rest = || {
        for _ in 0..40 {
            time.set(time.get() + Duration::from_millis(16));
            slint::platform::update_timers_and_animations();
            ui.get_place();
        }
    };

    wheel(-100.0);
    rest();
    assert_eq!(ui.get_place().round(), -100.0);

    // One screen at a time, for which the window's height comes in.
    wheel(WheelStep::Page.distance(-1.0, 300.0));
    rest();
    assert_eq!(ui.get_place().round(), -250.0);

    // Two steps in a row go two pages.
    wheel(-300.0);
    wheel(-300.0);
    rest();
    assert_eq!(ui.get_place().round(), -550.0);
}
