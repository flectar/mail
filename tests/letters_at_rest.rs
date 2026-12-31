//! The letters that the last picture doesn't show go while the window rests
//! (src/main.rs). That wakes nothing, and every picture after it looks the same.
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType, drop_old_glyphs},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]

    export component Letters inherits Window {
        in property <int> view;
        width: 900px;
        height: 700px;

        // Each view has sizes of its own, so none has a letter of another.
        for row in 8 : Text {
            x: 10px;
            y: row * 86px;
            font-size: (30 + 3 * row + root.view) * 1px;
            text: "The quick brown fox jumps over 0123456789";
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
fn a_rest_without_old_letters_wakes_nothing_and_changes_no_picture() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = Letters::new().unwrap();
    window.set_size(slint::PhysicalSize::new(900, 700));
    ui.show().unwrap();
    let picture = |view: i32| {
        ui.set_view(view);
        window.request_redraw();
        clock.set(clock.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
        let mut pixels = vec![Rgb8Pixel::default(); 900 * 700];
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 900);
        }));
        pixels
    };
    let first: Vec<_> = (0..3).map(&picture).collect();
    assert!(first[0] != first[1] && first[1] != first[2]);
    for view in [2, 0, 1, 1, 2, 0] {
        assert!(picture(view) == first[view as usize], "view {view}");
        drop_old_glyphs();
        assert!(!window.has_active_animations());
        assert_eq!(slint::platform::duration_until_next_timer_update(), None);
        assert!(!window.draw_if_needed(|_| ()), "a rest asks for a picture");
    }
}
