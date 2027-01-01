//! The change handlers run as soon as a window has its new size, while what had
//! the focus is still there (patches/slint-core, 0072).

use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, PhysicalSize};
use std::{cell::RefCell, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    export component Resized inherits Window {
        callback resized(length);
        changed width => { root.resized(self.width); }

        if root.width > 500px : TextInput {
            init => { self.focus(); }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn window() -> Resized {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let window = Resized::new().unwrap();
    window.window().set_size(PhysicalSize::new(800, 400));
    window.show().unwrap();
    slint::platform::update_timers_and_animations();
    window
}

fn has_focus(window: &Resized) -> bool {
    WindowInner::from_pub(window.window())
        .focus_item
        .borrow()
        .upgrade()
        .is_some()
}

#[test]
fn a_handler_sees_what_had_the_focus() {
    let window = window();
    assert!(has_focus(&window));
    let seen = Rc::new(RefCell::new(Vec::new()));
    window.on_resized({
        let (seen, window) = (seen.clone(), window.as_weak());
        move |width| {
            let focus = has_focus(&window.unwrap());
            seen.borrow_mut().push((width, focus));
        }
    });
    window.window().set_size(PhysicalSize::new(400, 400));
    // As the next frame starts.
    WindowInner::from_pub(window.window()).ensure_tree_instantiated();
    assert_eq!(*seen.borrow(), [(400., true)]);
    assert!(!has_focus(&window));
}

#[test]
fn a_handler_that_resizes_the_window_runs_again_afterwards() {
    let window = window();
    let seen = Rc::new(RefCell::new(Vec::new()));
    window.on_resized({
        let (seen, window) = (seen.clone(), window.as_weak());
        move |width| {
            seen.borrow_mut().push(width);
            if width > 600. {
                let window = window.unwrap();
                window.window().set_size(PhysicalSize::new(600, 400));
                seen.borrow_mut().push(0.);
            }
        }
    });
    window.window().set_size(PhysicalSize::new(900, 400));
    assert_eq!(*seen.borrow(), [900., 0.]);
    slint::platform::update_timers_and_animations();
    assert_eq!(*seen.borrow(), [900., 0., 600.]);
}
