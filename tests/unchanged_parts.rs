//! What didn't change isn't looked through for what to repaint
//! (patches/slint-core, 0057). Whatever does change still shows, and at once:
//! each step runs in a window that repaints parts of its picture and in one
//! that paints all of it, and both must look the same.
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{Color, ComponentHandle, Model, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    // More items than a part needs to be passed over as a whole.
    component Dots inherits Rectangle {
        in property <color> ink;
        for i in 20: Rectangle {
            x: 4px + i * 9px;
            y: 3px;
            width: 6px;
            height: 6px;
            background: Math.mod(i, 2) == 0 ? root.ink : gray;
        }
    }

    component Row inherits Rectangle {
        in property <color> ink;
        in property <bool> extra;
        height: 14px;
        Dots { width: 100%; height: 12px; ink: root.ink; }
        // Gone while the part above it shows.
        Rectangle {
            x: 150px;
            y: 2px;
            width: 20px;
            height: 10px;
            opacity: root.extra ? 0 : 1;
            Rectangle { background: root.ink; }
        }
        if root.extra: Dots { x: 6px; y: 4px; width: 100px; height: 8px; ink: red; }
    }

    export struct Line { color: color, extra: bool, order: int }

    export component Parts inherits Window {
        in property <[Line]> lines;
        in property <length> scrolled;
        in property <length> room: 60px;
        in property <color> still: green;
        in property <length> place: 10px;
        in property <float> see-through: 1;
        in property <length> down;
        in property <bool> beside: true;
        public function open-popup() { popup.show(); }
        public function close-popup() { popup.close(); }

        width: 200px;
        height: 200px;
        background: white;

        Rectangle {
            y: 0px;
            height: root.room;
            clip: true;
            Rectangle {
                y: -root.scrolled;
                height: 400px;
                for line[i] in root.lines: Row {
                    y: i * 15px;
                    width: 100%;
                    ink: line.color;
                    extra: line.extra;
                }
            }
        }

        // Rows on top of one another.
        Rectangle {
            y: 70px;
            height: 20px;
            for line in root.lines: Dots {
                x: line.order * 2px;
                y: line.order * 1px;
                z: line.order;
                width: 150px;
                height: 14px;
                background: line.color;
                ink: white;
            }
        }

        Rectangle {
            y: 100px + root.down;
            height: 40px;
            opacity: root.see-through;
            Dots { y: 0px; height: 12px; ink: root.still; }
            Dots {
                x: root.place;
                y: 16px;
                width: 190px;
                height: 12px;
                ink: blue;
                animate x { duration: 200ms; }
            }
        }

        if root.beside: Dots { y: 150px; height: 12px; ink: root.still; }

        popup := PopupWindow {
            x: 30px;
            y: 20px;
            width: 90px;
            height: 100px;
            close-policy: no-auto-close;
            Rectangle {
                background: yellow;
                Dots { y: 30px; height: 12px; ink: root.still; }
            }
        }
    }
}

const SIDE: u32 = 200;

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    /// The window that the next component gets.
    static NEXT: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(NEXT.take().expect("a window for the component"))
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

fn new_window(kind: RepaintBufferType) -> Rc<MinimalSoftwareWindow> {
    let _ = slint::platform::set_platform(Box::new(Headless));
    let window = MinimalSoftwareWindow::new(kind);
    window.set_size(slint::PhysicalSize::new(SIDE, SIDE));
    NEXT.set(Some(window.clone()));
    window
}

/// One component with the pictures of its window, of which it paints one after the other.
struct Shown {
    ui: Parts,
    lines: Rc<VecModel<Line>>,
    window: Rc<MinimalSoftwareWindow>,
    pictures: RefCell<Vec<Vec<Rgb8Pixel>>>,
}

impl Shown {
    fn new(kind: RepaintBufferType, pictures: usize) -> Self {
        let window = new_window(kind);
        let ui = Parts::new().unwrap();
        let lines = Rc::new(VecModel::from_iter((0..12).map(line)));
        ui.set_lines(ModelRc::from(lines.clone()));
        ui.show().unwrap();
        let blank = vec![Rgb8Pixel::new(255, 0, 255); (SIDE * SIDE) as usize];
        Self {
            ui,
            lines,
            window,
            pictures: RefCell::new(vec![blank; pictures]),
        }
    }

    /// Paints if there is something to paint, and gives the picture that shows then.
    fn picture(&self) -> Vec<Rgb8Pixel> {
        let mut pictures = self.pictures.borrow_mut();
        self.window.draw_if_needed(|renderer| {
            pictures.rotate_right(1);
            renderer.render(&mut pictures[0], SIDE as usize);
        });
        pictures[0].clone()
    }
}

fn line(order: i32) -> Line {
    Line {
        color: Color::from_rgb_u8(0, 20 * order as u8, 200),
        extra: false,
        order,
    }
}

fn change_line(shown: &Shown, row: usize, change: impl Fn(&mut Line)) {
    let mut line = shown.lines.row_data(row).unwrap();
    change(&mut line);
    shown.lines.set_row_data(row, line);
}

/// Something that happens to the window, and what it is.
type Step = (&'static str, fn(&Shown));

const RED: Color = Color::from_rgb_u8(255, 0, 0);
const BLACK: Color = Color::from_rgb_u8(0, 0, 0);

const STEPS: &[Step] = &[
    ("a row changes", |s| change_line(s, 1, |l| l.color = RED)),
    ("it changes again in the next picture", |s| {
        change_line(s, 1, |l| l.color = BLACK)
    }),
    ("a part that was painted long ago changes", |s| {
        s.ui.set_still(RED)
    }),
    ("nothing changes", |s| s.window.request_redraw()),
    ("the row changes after a while", |s| {
        change_line(s, 1, |l| l.color = RED)
    }),
    ("a row changes out of view", |s| {
        change_line(s, 9, |l| l.color = RED)
    }),
    ("it scrolls into view", |s| s.ui.set_scrolled(100.)),
    ("rows out of view change", |s| {
        change_line(s, 0, |l| l.color = BLACK)
    }),
    ("they come back", |s| s.ui.set_scrolled(0.)),
    ("nothing of the rows is in view", |s| s.ui.set_room(0.)),
    ("they change meanwhile", |s| {
        change_line(s, 2, |l| l.color = BLACK)
    }),
    ("they are in view again", |s| s.ui.set_room(60.)),
    ("less of them is in view", |s| s.ui.set_room(20.)),
    ("more of them is in view", |s| s.ui.set_room(65.)),
    ("a row gets a part", |s| {
        change_line(s, 1, |l| l.extra = true)
    }),
    ("another one gets it", |s| {
        change_line(s, 2, |l| l.extra = true)
    }),
    ("the first one loses it", |s| {
        change_line(s, 1, |l| l.extra = false)
    }),
    ("a row comes first", |s| s.lines.insert(0, line(5))),
    ("a row goes", |s| {
        s.lines.remove(2);
    }),
    ("two rows trade places", |s| s.lines.swap(0, 2)),
    ("a row goes to the front", |s| {
        change_line(s, 3, |l| l.order = 20)
    }),
    ("and to the back", |s| change_line(s, 3, |l| l.order = 0)),
    ("a popup opens over parts that stay the same", |s| {
        s.ui.invoke_open_popup()
    }),
    ("something under it changes", |s| {
        change_line(s, 2, |l| l.color = RED)
    }),
    ("it closes", |s| s.ui.invoke_close_popup()),
    ("a part fades", |s| s.ui.set_see_through(0.5)),
    ("it is gone", |s| s.ui.set_see_through(0.)),
    ("it changes while it can't be seen", |s| {
        s.ui.set_still(BLACK)
    }),
    ("it is back", |s| s.ui.set_see_through(1.)),
    ("it is gone again", |s| s.ui.set_see_through(0.)),
    ("it moves while it can't be seen", |s| s.ui.set_down(5.)),
    ("it is back in another place", |s| s.ui.set_see_through(1.)),
    ("a row changes while a part of it can't be seen", |s| {
        change_line(s, 0, |l| l.color = BLACK)
    }),
    ("the row goes", |s| {
        s.lines.remove(0);
    }),
    ("a part is destroyed", |s| s.ui.set_beside(false)),
    ("it is made again", |s| s.ui.set_beside(true)),
    ("all rows are new", |s| {
        s.lines.set_vec((3..9).map(line).collect::<Vec<_>>())
    }),
    ("all rows go", |s| s.lines.set_vec(Vec::new())),
];

fn check(kind: RepaintBufferType, pictures: usize, at_rest: usize) {
    let part = Shown::new(kind, pictures);
    let whole = Shown::new(RepaintBufferType::NewBuffer, 1);
    let same = |what: &str| {
        let wrong = part
            .picture()
            .iter()
            .zip(&whole.picture())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(wrong, 0, "pixels after: {what} ({kind:?})");
    };
    for _ in 0..at_rest {
        part.window.request_redraw();
        same("the start");
    }
    for (what, step) in STEPS {
        step(&part);
        step(&whole);
        same(what);
        // What is left over from the step.
        part.window.request_redraw();
        same(what);
    }
}

#[test]
fn a_change_shows_in_the_next_picture() {
    // An unchanged part is only known after its second visit.
    check(RepaintBufferType::ReusedBuffer, 1, 3);
}

#[test]
fn a_change_shows_right_after_the_start() {
    check(RepaintBufferType::ReusedBuffer, 1, 0);
}

#[test]
fn a_change_shows_in_both_of_two_buffers() {
    check(RepaintBufferType::SwappedBuffers, 2, 3);
}

#[test]
fn a_part_that_was_painted_with_another_shows_its_own_change() {
    let part = Shown::new(RepaintBufferType::ReusedBuffer, 1);
    let whole = Shown::new(RepaintBufferType::NewBuffer, 1);
    let same = |what: &str| assert!(part.picture() == whole.picture(), "{what}");
    same("the start");
    // The rows lie on top of one another, so each change paints the others as well. The next one
    // changes right after that, without a picture in between.
    for step in 0..40 {
        for shown in [&part, &whole] {
            change_line(shown, step * 5 % 12, |l| {
                l.color = Color::from_rgb_u8(6 * step as u8, 90, 0)
            });
            if step % 7 == 6 {
                shown
                    .ui
                    .set_still(Color::from_rgb_u8(0, 6 * step as u8, 90));
            }
        }
        same(&format!("step {step}"));
    }
}

#[test]
fn a_part_that_cant_be_seen_is_not_repainted() {
    let shown = Shown::new(RepaintBufferType::ReusedBuffer, 1);
    let mut buffer = vec![Rgb8Pixel::default(); (SIDE * SIDE) as usize];
    // The areas that the next picture repaints, from the top to the bottom of each.
    let mut repainted = || {
        let mut areas = Vec::new();
        shown.window.request_redraw();
        shown.window.draw_if_needed(|renderer| {
            for (origin, size) in renderer.render(&mut buffer, SIDE as usize).iter() {
                areas.push(origin.y..origin.y + size.height as i32);
            }
        });
        areas
    };
    repainted();
    shown.ui.set_see_through(0.);
    assert!(!repainted().is_empty());
    assert!(repainted().is_empty());

    // Only the part below it shows the change.
    shown.ui.set_still(RED);
    let areas = repainted();
    assert!(
        !areas.is_empty() && areas.iter().all(|area| area.start >= 150),
        "{areas:?}"
    );
    assert!(repainted().is_empty());
    shown.ui.set_down(5.);
    assert!(repainted().is_empty());
    shown.ui.set_see_through(1.);
    assert!(repainted().iter().any(|area| area.start < 150));
}

#[test]
fn an_animation_runs_to_its_end() {
    let part = Shown::new(RepaintBufferType::ReusedBuffer, 1);
    let whole = Shown::new(RepaintBufferType::NewBuffer, 1);
    for _ in 0..3 {
        part.window.request_redraw();
        part.picture();
    }
    let start = part.picture();
    // Its parts have to have a place that they can move away from.
    whole.picture();
    part.ui.set_place(-30.);
    whole.ui.set_place(-30.);
    let mut before = start;
    let mut moves = 0;
    for _ in 0..16 {
        CLOCK.set(CLOCK.get() + Duration::from_millis(20));
        slint::platform::update_timers_and_animations();
        let now = part.picture();
        assert!(now == whole.picture(), "after {moves} moves");
        moves += usize::from(now != before);
        before = now;
    }
    assert!(moves >= 8, "{moves} moves");
    assert!(!part.window.has_active_animations());
}
