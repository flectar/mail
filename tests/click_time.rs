//! A double click counts by when its presses were made, not by when a busy app
//! gets to them (patches/slint-core, 0076).

use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    export component Rows inherits Window {
        in-out property <int> clicks;
        in-out property <int> double-clicks;
        out property <int> start: text.anchor-position-byte-offset;
        out property <int> end: text.cursor-position-byte-offset;
        callback clicked;
        width: 200px;
        height: 200px;

        TouchArea {
            height: 100px;
            y: 0px;
            clicked => {
                root.clicks += 1;
                root.clicked();
            }
            double-clicked => { root.double-clicks += 1; }
        }
        text := TextInput {
            y: 100px;
            height: 100px;
            text: "one two three";
        }
    }
}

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

struct App {
    ui: Rows,
    clock: Rc<Cell<Duration>>,
}

impl App {
    fn new() -> Self {
        let clock = Rc::new(Cell::new(Duration::from_secs(10)));
        slint::platform::set_platform(Box::new(Headless {
            window: MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = Rows::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(200, 200));
        ui.show().unwrap();
        Self { ui, clock }
    }

    /// Every click keeps the app busy for this long.
    fn busy(&self, time: Duration) {
        let clock = self.clock.clone();
        self.ui.on_clicked(move || clock.set(clock.get() + time));
    }

    fn wait(&self, ms: u64) {
        self.clock.set(self.clock.get() + Duration::from_millis(ms));
    }

    /// A click whose press the system says was `made` then.
    fn click(&self, y: f32, made: Option<u32>) {
        let position = LogicalPosition::new(4.0, y);
        let button = PointerEventButton::Left;
        let window = self.ui.window();
        let inner = WindowInner::from_pub(window);
        inner.set_press_time(made);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        inner.set_press_time(None);
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }
}

#[test]
fn a_double_click_counts_while_the_app_is_busy() {
    let app = App::new();
    app.busy(Duration::from_secs(1));
    app.click(50.0, Some(5_000));
    app.click(50.0, Some(5_100));
    assert_eq!((app.ui.get_clicks(), app.ui.get_double_clicks()), (2, 1));
}

#[test]
fn two_clicks_a_second_apart_are_none_however_late_the_app_gets_to_them() {
    let app = App::new();
    app.click(50.0, Some(5_000));
    app.click(50.0, Some(6_000));
    assert_eq!((app.ui.get_clicks(), app.ui.get_double_clicks()), (2, 0));
}

#[test]
fn the_systems_clock_may_wrap_around() {
    let app = App::new();
    app.busy(Duration::from_secs(1));
    app.click(50.0, Some(u32::MAX - 49));
    app.click(50.0, Some(50));
    assert_eq!(app.ui.get_double_clicks(), 1);
}

#[test]
fn a_press_from_before_the_last_one_starts_anew() {
    let app = App::new();
    app.click(50.0, Some(5_000));
    app.click(50.0, Some(4_900));
    assert_eq!(app.ui.get_double_clicks(), 0);
}

#[test]
fn without_a_time_it_counts_when_the_app_gets_to_them() {
    for unknown in [None, Some(0)] {
        // Slint has one platform for a thread.
        std::thread::spawn(move || {
            let app = App::new();
            app.click(50.0, unknown);
            app.wait(499);
            app.click(50.0, unknown);
            assert_eq!(app.ui.get_double_clicks(), 1);
            app.wait(501);
            app.click(50.0, unknown);
            app.wait(501);
            app.click(50.0, unknown);
            assert_eq!(app.ui.get_double_clicks(), 1);
            // The system tells of one of the two only.
            app.wait(100);
            app.click(50.0, Some(77_000));
            assert_eq!(app.ui.get_double_clicks(), 2);
        })
        .join()
        .unwrap();
    }
}

#[test]
fn a_text_takes_a_word_and_a_line() {
    let app = App::new();
    let selected = |app: &App| (app.ui.get_start(), app.ui.get_end());
    app.click(105.0, Some(5_000));
    app.wait(1_000);
    app.click(105.0, Some(5_100));
    assert_eq!(selected(&app), (0, 3));
    app.wait(1_000);
    app.click(105.0, Some(5_200));
    assert_eq!(selected(&app), (0, 13));
    // The fourth comes much later, but the app gets to it at once.
    app.click(105.0, Some(9_000));
    let (start, end) = selected(&app);
    assert_eq!(start, end);
}
