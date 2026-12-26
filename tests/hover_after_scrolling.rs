//! Once a list has come to rest, the row under the mouse is the one that is
//! lit up, and no other (patches/slint-core, 0023).
use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Rgb8Pixel};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ListView } from "../ui/scroll-view.slint";

    export component Rows inherits Window {
        in-out property <length> place <=> list.content-y;
        width: 100px;
        height: 400px;
        background: black;

        list := ListView {
            for index in 200 : Rectangle {
                height: 60px;
                background: area.has-hover ? red : black;

                area := TouchArea { }
            }
        }
    }
}

const X: f32 = 40.0;
const Y: f32 = 210.0;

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

struct Screen {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    pixels: Vec<Rgb8Pixel>,
    rows: Rows,
}

impl Screen {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let rows = Rows::new().unwrap();
        rows.window().set_size(slint::PhysicalSize::new(100, 400));
        rows.show().unwrap();
        let mut screen = Self {
            window,
            clock,
            pixels: vec![Rgb8Pixel::default(); 100 * 400],
            rows,
        };
        screen.frames(2);
        screen.window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(X, Y),
        });
        screen.frames(2);
        screen.assert_lit_up("the mouse came in");
        screen
    }

    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.clock.set(self.clock.get() + Duration::from_millis(16));
            slint::platform::update_timers_and_animations();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut self.pixels, 100);
            });
        }
    }

    fn wheel(&self, delta_y: f32, phase: TouchPhase) {
        self.window
            .dispatch_event(WindowEvent::internal(InternalEvent::Mouse(
                BackendMouseEvent::Wheel {
                    position: LogicalPoint::new(X, Y),
                    delta_x: 0.0,
                    delta_y,
                    phase,
                },
            )));
    }

    /// Exactly the row under the mouse is red.
    #[track_caller]
    fn assert_lit_up(&self, when: &str) {
        let top = -self.rows.get_place();
        let row = ((top + Y) / 60.0).floor();
        let lit = (0..400)
            .filter(|y| self.pixels[y * 100 + X as usize].r > 128)
            .collect::<Vec<_>>();
        let wanted = (0..400)
            .filter(|y| ((top + *y as f32 + 0.5) / 60.0).floor() == row)
            .collect::<Vec<_>>();
        let ends = |rows: &[usize]| (rows.first().copied(), rows.last().copied(), rows.len());
        assert_eq!(ends(&lit), ends(&wanted), "{when}");
    }
}

#[test]
fn after_a_turn_of_the_wheel() {
    let mut screen = Screen::new();
    for delta in [-100.0, -100.0, -700.0, 100.0, 700.0] {
        let before = screen.rows.get_place();
        screen.wheel(delta, TouchPhase::Moved);
        screen.frames(30);
        assert_ne!(screen.rows.get_place(), before);
        screen.assert_lit_up(&format!("scrolled by {delta}"));
    }
}

#[test]
fn after_a_fling_on_a_touchpad() {
    let mut screen = Screen::new();
    screen.wheel(0.0, TouchPhase::Started);
    for _ in 0..8 {
        screen.wheel(-30.0, TouchPhase::Moved);
        screen.frames(1);
    }
    screen.wheel(0.0, TouchPhase::Ended);
    let let_go = screen.rows.get_place();
    screen.frames(400);
    assert!(screen.rows.get_place() < let_go - 50.0, "it went on");
    screen.assert_lit_up("the fling is over");
}

#[test]
fn not_when_the_mouse_has_left() {
    let mut screen = Screen::new();
    screen.wheel(-100.0, TouchPhase::Moved);
    screen.frames(2);
    screen.window.dispatch_event(WindowEvent::PointerExited);
    screen.frames(30);
    assert!(screen.pixels.iter().all(|pixel| pixel.r < 128));
}
