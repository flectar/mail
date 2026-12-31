//! The filter for a window's events hears of every frame on a Mac too, where a
//! display link draws them. The mail waits for the frame that marks its row,
//! and what a window only needs for its next frames goes once none came for a
//! while.

#[cfg(not(target_os = "macos"))]
fn main() {}

// Windows are made on the main thread there, which the test harness keeps.
#[cfg(target_os = "macos")]
fn main() {
    use slint::ComponentHandle;
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    slint::slint! {
        #[edition = "1.19"]
        export component Ground inherits Window {
            in property <color> fill: red;
            width: 100px;
            height: 100px;
            background: root.fill;
        }
    }

    let frames = Rc::new(Cell::new(0));
    let answer = Rc::new(Cell::new(EventResult::Propagate));
    let app = Ground::new().unwrap();
    app.window().on_winit_window_event({
        let (frames, answer) = (frames.clone(), answer.clone());
        move |_, event| {
            if !matches!(event, WindowEvent::RedrawRequested) {
                return EventResult::Propagate;
            }
            frames.set(frames.get() + 1);
            answer.get()
        }
    });
    app.show().unwrap();

    // The first frames come with the window, and each change after them has
    // one of its own. A frame that the filter kept back leaves the window as it
    // was, so a change after it asks for none, but the window can.
    let step = Rc::new(Cell::new(0));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), {
        let (app, step, frames) = (app.as_weak(), step.clone(), frames.clone());
        move || {
            let app = app.unwrap();
            let heard = frames.replace(0);
            assert!(heard > 0, "no frame after step {}", step.get());
            step.set(step.get() + 1);
            answer.set(if step.get() == 2 {
                EventResult::PreventDefault
            } else {
                EventResult::Propagate
            });
            match step.get() {
                1 => app.set_fill(slint::Color::from_rgb_u8(0, 0, 255)),
                2 => app.set_fill(slint::Color::from_rgb_u8(0, 255, 0)),
                3 => app.window().request_redraw(),
                _ => slint::quit_event_loop().unwrap(),
            }
        }
    });
    slint::run_event_loop().unwrap();
    assert_eq!(step.get(), 4);
}
