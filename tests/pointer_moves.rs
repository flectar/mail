//! A move of the mouse that changes nothing doesn't look through the whole
//! window for something to build (patches/slint-core, 0056), and what a move
//! or anything else does change is still there in time. A mouse that reports
//! 1000 positions a second gets no more through than others
//! (patches/slint-winit, 0056).
#![allow(unexpected_cfgs)] // slint_check_skipped_visits, which only i-slint-core declares

#[path = "../crates/i-slint-backend-winit/pointer_moves.rs"]
mod pointer_moves;

use i_slint_core::animations::Instant;
use pointer_moves::PointerMoves;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, ModelTracker, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

/// With this, the core walks all the same, to see that nothing was left to build.
const WALKS_ANYWAY: bool = cfg!(slint_check_skipped_visits);

slint::slint! {
    #[edition = "1.19"]
    import { ListView } from "std-widgets.slint";

    export component Plain inherits Window {
        in property <[int]> rows;
        in-out property <length> place <=> list.content-y;
        out property <length> all-rows: list.content-height;
        in-out property <int> built;
        callback moved;
        width: 200px;
        height: 400px;

        list := ListView {
            for row in root.rows: Rectangle {
                height: 40px;
                background: area.has-hover ? red : black;
                init => { root.built += 1; }
                area := TouchArea {
                    moved => { root.moved(); }
                    pointer-event(event) => {
                        if event.kind == PointerEventKind.move { root.moved(); }
                    }
                }
            }
        }
        public function go-to(row: int) {
            list.ensure-row-visible(row, ScrollBehavior.smooth);
        }
    }

    export component Parts inherits Window {
        in-out property <int> by-mouse;
        in-out property <int> by-time;
        in-out property <int> in-popup;
        in property <bool> wide;
        property <length> reach: root.wide ? 100px : 0px;
        width: 200px;
        height: 400px;
        animate reach { duration: 100ms; }

        area := TouchArea { }
        if area.mouse-x > 100px: Rectangle { init => { root.by-mouse += 1; } }
        if root.reach > 50px: Rectangle { init => { root.by-time += 1; } }

        popup := PopupWindow {
            x: 0px;
            y: 0px;
            width: 100px;
            height: 100px;
            close-policy: no-auto-close;
            inside := TouchArea { }
            if inside.mouse-y > 50px: Rectangle { init => { root.in-popup += 1; } }
        }
        public function open() { popup.show(); }
        public function hide-popup() { popup.close(); }
    }
}

/// Rows that count how often somebody asks for their number. A list does so
/// each time it is looked through for something to build.
struct Counted {
    rows: VecModel<i32>,
    asked: Cell<usize>,
}

impl Model for Counted {
    type Data = i32;
    fn row_count(&self) -> usize {
        self.asked.set(self.asked.get() + 1);
        self.rows.row_count()
    }
    fn row_data(&self, row: usize) -> Option<i32> {
        self.rows.row_data(row)
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        self.rows.model_tracker()
    }
}

struct Headless {
    windows: Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        self.windows.borrow_mut().push(window.clone());
        Ok(window)
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

struct Screen {
    windows: Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>,
    clock: Rc<Cell<Duration>>,
}

impl Screen {
    fn new() -> Self {
        let screen = Self {
            windows: Default::default(),
            clock: Default::default(),
        };
        slint::platform::set_platform(Box::new(Headless {
            windows: screen.windows.clone(),
            clock: screen.clock.clone(),
        }))
        .unwrap();
        screen
    }

    fn show(&self, component: &impl ComponentHandle) {
        component
            .window()
            .set_size(slint::PhysicalSize::new(200, 400));
        component.show().unwrap();
        self.frames(2);
    }

    fn wait(&self, ms: u64) {
        self.clock.set(self.clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
    }

    fn frames(&self, count: usize) {
        for _ in 0..count {
            self.wait(16);
            for window in self.windows.borrow().iter() {
                window.draw_if_needed(|renderer| {
                    renderer.render(&mut [Rgb8Pixel::default(); 200 * 400], 200);
                });
            }
        }
    }

    /// One millisecond later the mouse is there.
    fn move_to(&self, component: &impl ComponentHandle, x: f32, y: f32) {
        self.clock.set(self.clock.get() + Duration::from_millis(1));
        component
            .window()
            .dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(x, y),
            });
    }
}

fn plain(rows: i32) -> (Plain, Rc<Counted>) {
    let ui = Plain::new().unwrap();
    let model = Rc::new(Counted {
        rows: (0..rows).collect::<Vec<_>>().into(),
        asked: Cell::new(0),
    });
    ui.set_rows(ModelRc::from(model.clone()));
    (ui, model)
}

#[test]
fn a_move_that_changes_nothing_looks_for_nothing() {
    let screen = Screen::new();
    let (ui, model) = plain(100);
    screen.show(&ui);
    screen.move_to(&ui, 20.0, 60.0);
    screen.frames(2);
    screen.move_to(&ui, 21.0, 60.0);

    model.asked.set(0);
    for step in 0..10 {
        screen.move_to(&ui, 22.0 + step as f32, 61.0 + step as f32);
    }
    assert!(WALKS_ANYWAY || model.asked.get() == 0);

    // One more row is a change.
    model.rows.push(100);
    screen.move_to(&ui, 22.0, 71.0);
    assert!(model.asked.get() > 0);
}

#[test]
fn a_part_that_waits_for_the_mouse_is_built() {
    let screen = Screen::new();
    let ui = Parts::new().unwrap();
    screen.show(&ui);
    for x in [10.0, 20.0, 99.0] {
        screen.move_to(&ui, x, 200.0);
    }
    assert_eq!(ui.get_by_mouse(), 0);
    screen.move_to(&ui, 101.0, 200.0);
    assert_eq!(ui.get_by_mouse(), 1);
    screen.move_to(&ui, 50.0, 200.0);
    screen.move_to(&ui, 150.0, 200.0);
    assert_eq!(ui.get_by_mouse(), 2);
}

#[test]
fn a_part_that_waits_for_an_animation_is_built() {
    let screen = Screen::new();
    let ui = Parts::new().unwrap();
    screen.show(&ui);
    screen.move_to(&ui, 10.0, 200.0);
    ui.set_wide(true);
    screen.move_to(&ui, 11.0, 200.0);
    assert_eq!(ui.get_by_time(), 0);
    screen.wait(30);
    screen.move_to(&ui, 12.0, 200.0);
    assert_eq!(ui.get_by_time(), 0);
    screen.wait(60);
    screen.move_to(&ui, 13.0, 200.0);
    assert_eq!(ui.get_by_time(), 1);
}

#[test]
fn rows_added_by_a_move_are_there_in_the_same_event() {
    let screen = Screen::new();
    let (ui, model) = plain(3);
    screen.show(&ui);
    screen.move_to(&ui, 20.0, 10.0);
    let built = ui.get_built();
    ui.on_moved({
        let model = model.clone();
        move || model.rows.push(0)
    });
    screen.move_to(&ui, 21.0, 10.0);
    assert!(model.rows.row_count() > 3);
    assert_eq!(ui.get_built() - built, model.rows.row_count() as i32 - 3);
}

#[test]
fn a_list_grows_with_rows_out_of_view() {
    let screen = Screen::new();
    let (ui, model) = plain(100);
    screen.show(&ui);
    screen.move_to(&ui, 20.0, 60.0);
    screen.move_to(&ui, 21.0, 60.0);
    assert_eq!(ui.get_all_rows(), 4000.0);
    model.rows.push(0);
    screen.move_to(&ui, 22.0, 60.0);
    assert_eq!(ui.get_all_rows(), 4040.0);
    model.rows.remove(100);
    screen.move_to(&ui, 23.0, 60.0);
    assert_eq!(ui.get_all_rows(), 4000.0);
}

#[test]
fn a_place_set_from_code_brings_its_rows() {
    let screen = Screen::new();
    let (ui, _model) = plain(100);
    screen.show(&ui);
    screen.move_to(&ui, 20.0, 60.0);
    let built = ui.get_built();
    ui.set_place(-2000.0);
    screen.move_to(&ui, 21.0, 60.0);
    assert!(ui.get_built() - built >= 10);
}

#[test]
fn a_smooth_scroll_arrives_at_a_far_row() {
    let screen = Screen::new();
    let (ui, model) = plain(2000);
    screen.show(&ui);
    ui.invoke_go_to(1500);
    for _ in 0..400 {
        screen.frames(1);
    }
    // At the lower edge.
    assert!(
        (ui.get_place() + 1501.0 * 40.0 - 400.0).abs() < 1.0,
        "{}",
        ui.get_place()
    );
    // And once it is there, nobody waits for it any more.
    screen.move_to(&ui, 20.0, 60.0);
    screen.move_to(&ui, 21.0, 60.0);
    model.asked.set(0);
    screen.move_to(&ui, 22.0, 60.0);
    assert!(WALKS_ANYWAY || model.asked.get() == 0);
}

#[test]
fn a_popup_and_a_second_window_build_their_own() {
    let screen = Screen::new();
    let first = Parts::new().unwrap();
    let second = Parts::new().unwrap();
    let (list, model) = plain(100);
    screen.show(&first);
    screen.show(&second);
    screen.show(&list);
    screen.move_to(&first, 10.0, 200.0);
    screen.move_to(&second, 10.0, 200.0);

    first.invoke_open();
    screen.move_to(&first, 10.0, 10.0);
    screen.move_to(&first, 10.0, 20.0);
    assert_eq!(first.get_in_popup(), 0);
    screen.move_to(&first, 10.0, 60.0);
    assert_eq!(first.get_in_popup(), 1);
    first.invoke_hide_popup();
    first.invoke_open();
    screen.move_to(&first, 10.0, 70.0);
    assert_eq!(first.get_in_popup(), 2);

    // A change that one window took in is still news to the other.
    second.set_wide(true);
    screen.move_to(&first, 11.0, 70.0);
    screen.wait(100);
    screen.move_to(&first, 12.0, 70.0);
    screen.move_to(&second, 11.0, 200.0);
    assert_eq!((first.get_by_time(), second.get_by_time()), (0, 1));
    model.rows.push(0);
    screen.move_to(&first, 13.0, 70.0);
    screen.move_to(&list, 20.0, 60.0);
    assert_eq!(list.get_all_rows(), 4040.0);
}

fn at(ms: u64) -> Instant {
    Duration::from_millis(1000 + ms).into()
}
fn same(a: &char, b: &char) -> bool {
    a == b
}

#[test]
fn the_first_move_goes_at_once_and_the_newest_of_the_next() {
    let moves = PointerMoves::default();
    assert_eq!(moves.take_due(at(0)), Ok(None));
    assert_eq!(moves.keep('a', 1, same), None);
    assert_eq!(moves.take_due(at(0)), Ok(Some(('a', 1))));

    assert_eq!(moves.keep('a', 2, same), None);
    assert_eq!(moves.take_due(at(1)), Err(Duration::from_millis(6)));
    assert_eq!(moves.keep('a', 3, same), None);
    assert_eq!(moves.take_due(at(2)), Err(Duration::from_millis(5)));
    // Nothing follows, and it still arrives.
    assert_eq!(moves.take_due(at(7)), Ok(Some(('a', 3))));
    assert_eq!(moves.take_due(at(8)), Ok(None));

    // After a pause at once again.
    moves.keep('a', 4, same);
    assert_eq!(moves.take_due(at(500)), Ok(Some(('a', 4))));
}

#[test]
fn an_ordinary_mouse_waits_for_nothing() {
    let moves = PointerMoves::default();
    for (step, ms) in [0, 8, 15, 24, 32, 39, 48].into_iter().enumerate() {
        moves.keep('a', step, same);
        assert_eq!(moves.take_due(at(ms)), Ok(Some(('a', step))));
    }
}

#[test]
fn a_fast_mouse_gets_one_in_seven_through() {
    let moves = PointerMoves::default();
    let handed_on = (0..700)
        .filter(|ms| {
            moves.keep('a', *ms, same);
            matches!(moves.take_due(at(*ms)), Ok(Some((_, newest))) if newest == *ms)
        })
        .count();
    assert_eq!(handed_on, 100);
}

#[test]
fn a_move_goes_ahead_of_the_next_event_and_of_another_window() {
    let moves = PointerMoves::default();
    moves.keep('a', 1, same);
    assert_eq!(moves.take_due(at(0)), Ok(Some(('a', 1))));
    // A press follows.
    moves.keep('a', 2, same);
    assert_eq!(moves.take(at(1)), Some(('a', 2)));
    assert_eq!(moves.take(at(1)), None);
    // That one counts for the time as well.
    moves.keep('a', 3, same);
    assert_eq!(moves.take_due(at(7)), Err(Duration::from_millis(1)));
    // The mouse goes over to another window.
    assert_eq!(moves.keep('b', 4, same), Some(('a', 3)));
    assert_eq!(moves.take_due(at(8)), Ok(Some(('b', 4))));
    // A clock that goes back holds nothing up.
    moves.keep('b', 5, same);
    assert_eq!(moves.take_due(at(2)), Ok(Some(('b', 5))));
}
