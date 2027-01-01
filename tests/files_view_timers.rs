//! The Files view asks Rust how far a transfer has come on a timer of its own.
//! It runs only during one, so a window that shows the view at rest has no timer
//! left and can sleep.
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { MotionSettings } from "../ui/design-system.slint";
    import { FilesView, FilesUi } from "../ui/views/files-view.slint";
    export { FilesUi }

    export component FilesViewTimersHarness inherits Window {
        in property <bool> shown: false;
        width: 1200px;
        height: 800px;

        if root.shown : FilesView {
            width: 1200px;
            height: 800px;
            available-width: 1200px;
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
fn the_files_view_asks_only_during_a_transfer() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = FilesViewTimersHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let asked = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = asked.clone();
    ui.global::<FilesUi>()
        .on_command(move |action, _, _| log.borrow_mut().push(action.into()));
    let count = |name: &str| {
        asked
            .borrow()
            .iter()
            .filter(|action| *action == name)
            .count()
    };
    // Walks the window, which builds or drops the view as `shown` says, then
    // lets the clock move.
    let run = |milliseconds: u64| {
        for _ in 0..milliseconds / 10 {
            let _ = ItemRc::new_root(WindowInner::from_pub(ui.window()).component())
                .visit_descendants(|_| ControlFlow::<()>::Continue(()));
            clock.set(clock.get() + Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
        }
    };

    run(2000);
    assert!(asked.borrow().is_empty(), "no view, nothing to ask for");
    assert!(
        slint::platform::duration_until_next_timer_update().is_none(),
        "a window without the view has no timer running"
    );

    ui.set_shown(true);
    run(2040);
    assert!(
        asked.borrow().is_empty(),
        "nothing to report without a transfer"
    );
    assert!(
        slint::platform::duration_until_next_timer_update().is_none(),
        "the view at rest has no timer running"
    );

    ui.global::<FilesUi>().set_busy(true);
    run(1040);
    assert_eq!(count("progress"), 10, "ten times a second in a transfer");
    ui.global::<FilesUi>().set_busy(false);
    run(1000);
    assert_eq!(count("progress"), 10, "and no more once it ends");

    ui.set_shown(false);
    run(20);
    asked.borrow_mut().clear();
    run(2000);
    assert!(
        asked.borrow().is_empty(),
        "the view is gone and so are its timers"
    );
    assert!(
        slint::platform::duration_until_next_timer_update().is_none(),
        "which leaves the window free to sleep"
    );
}
