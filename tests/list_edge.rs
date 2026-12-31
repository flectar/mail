//! The fade at the lower end of a list is there with the first rows, and comes and goes
//! gradually as the list is scrolled.
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ScrollFade } from "../ui/components/scroll-fade.slint";
    export { MotionSettings } from "../ui/design-system.slint";

    export component Edge inherits Window {
        in property <length> scrolled <=> fade.content-y;
        in property <length> rows <=> fade.content-height;
        width: 20px;
        height: 100px;
        background: black;
        fade := ScrollFade {
            width: 20px;
            height: 100px;
            surface-color: white;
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

#[test]
fn the_fade_comes_with_the_rows_and_gradually_with_scrolling() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = Edge::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(true);
    window.set_size(slint::PhysicalSize::new(20, 100));
    ui.show().unwrap();

    // How much of the fade shows in the last row, after `wait` milliseconds.
    let shows = |wait| {
        clock.set(clock.get() + Duration::from_millis(wait));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let mut frame = vec![Rgb8Pixel::default(); 20 * 100];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut frame, 20);
        });
        frame[20 * 99].r
    };
    assert_eq!(shows(0), 0);
    ui.set_rows(1000.);
    let whole = shows(0);
    assert!(whole > 240, "{whole} with the first rows");
    assert_eq!(shows(1000), whole);

    let gradually = |shown: u8| 10 < shown && shown < whole - 10;
    ui.set_scrolled(-900.);
    shows(0);
    assert!(gradually(shows(40)));
    assert_eq!(shows(1000), 0);
    ui.set_scrolled(-500.);
    shows(0);
    assert!(gradually(shows(40)));
    assert_eq!(shows(1000), whole);
}
