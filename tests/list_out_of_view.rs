//! The window looks for new parts only after something changed that they depend
//! on (patches/slint-core, 0056). A list hears of rows that come and go below
//! what shows all the same, as its height changes with them.
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, ModelTracker, Rgb8Pixel};
use std::{cell::Cell, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    import { ListView } from "std-widgets.slint";

    export component Listed inherits Window {
        in property <[int]> rows;
        in property <bool> shown: true;
        out property <length> total: list.content-height;
        in-out property <length> scrolled <=> list.content-y;
        out property <int> made;
        width: 100px;
        height: 100px;
        list := ListView {
            for row in root.rows: Rectangle {
                height: 20px;
                init => { root.made += 1; }
            }
        }
        if root.shown: Rectangle {
            width: 10px;
            height: 10px;
            init => { root.made += 100; }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Counts how often its length is asked for.
struct Counted {
    rows: Cell<usize>,
    asked: Rc<Cell<usize>>,
    notify: slint::ModelNotify,
}

impl Counted {
    fn add(&self, count: usize) {
        let rows = self.rows.replace(self.rows.get() + count);
        self.notify.row_added(rows, count);
    }

    fn remove(&self, count: usize) {
        self.rows.set(self.rows.get() - count);
        self.notify.row_removed(self.rows.get(), count);
    }
}

impl Model for Counted {
    type Data = i32;

    fn row_count(&self) -> usize {
        self.asked.set(self.asked.get() + 1);
        self.rows.get()
    }

    fn row_data(&self, row: usize) -> Option<i32> {
        (row < self.rows.get()).then_some(row as i32)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

#[test]
fn a_list_hears_of_rows_out_of_view() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    window.set_size(slint::PhysicalSize::new(100, 100));
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = Listed::new().unwrap();
    let asked = Rc::new(Cell::new(0));
    let rows = Rc::new(Counted {
        rows: Cell::new(50),
        asked: asked.clone(),
        notify: Default::default(),
    });
    ui.set_rows(ModelRc::from(rows.clone()));
    ui.show().unwrap();

    let mut buffer = vec![Rgb8Pixel::default(); 100 * 100];
    window.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, 100);
    });
    let mut x = 0.;
    let mut event = || {
        x += 1.;
        let position = LogicalPosition::new(x, 50.);
        window.dispatch_event(WindowEvent::PointerMoved { position });
    };
    event();
    event();
    assert_eq!(ui.get_total(), 50. * 20.);
    let made = ui.get_made();

    // The list isn't laid out again for events that change nothing.
    asked.set(0);
    event();
    event();
    assert_eq!(asked.get(), 0);

    // Its height, and with it the scroll bar, follows rows that come or go below what shows.
    rows.add(10);
    event();
    assert_eq!(ui.get_total(), 60. * 20.);
    rows.remove(30);
    event();
    assert_eq!(ui.get_total(), 30. * 20.);
    assert_eq!(ui.get_made(), made, "rows made out of view");

    // A list without rows stays at its top, where the next ones start.
    rows.remove(30);
    event();
    event();
    ui.set_scrolled(-300.);
    event();
    assert_eq!(ui.get_scrolled(), 0.);
    rows.add(30);
    event();
    assert_eq!(ui.get_scrolled(), 0.);
    let made = ui.get_made();

    // A part that comes back is there after the next event.
    ui.set_shown(false);
    event();
    ui.set_shown(true);
    event();
    assert_eq!(ui.get_made(), made + 100);
}
