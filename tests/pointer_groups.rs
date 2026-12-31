//! An event of the pointer isn't sent to the parts of the window that the pointer
//! isn't over (patches/slint-core, 0071). Whatever the pointer is over still gets
//! it: the same random events go to a window that knows its parts from its last
//! picture, and to one that is always painted anew, where each event goes through all of it.
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    export global Seen {
        callback seen(string, int);
    }

    component Area inherits Rectangle {
        in property <string> name;
        in property <bool> scrolls;
        touch := TouchArea {
            mouse-cursor: pointer;
            changed has-hover => { Seen.seen(root.name + (self.has-hover ? " in" : " out"), 0); }
            changed pressed => { Seen.seen(root.name + (self.pressed ? " down" : " up"), 0); }
            pointer-event(e) => { Seen.seen(root.name + " event", round(self.mouse-x / 1px) * 1000 + round(self.mouse-y / 1px)); }
            clicked => { Seen.seen(root.name + " clicked", 0); }
            scroll-event(e) => {
                Seen.seen(root.name + " wheel", 0);
                return root.scrolls ? accept : reject;
            }
        }
    }

    // More items than a part needs to be passed over as a whole.
    component Many inherits Rectangle {
        in property <string> name;
        in property <bool> scrolls;
        for i in 6: Area {
            name: root.name + "." + i;
            scrolls: root.scrolls && i == 3;
            x: 4px + i * 14px;
            y: 2px;
            width: 12px;
            height: 10px;
        }
        // Outside of what it is in.
        Area { name: root.name + ".beside"; x: -7px; y: 9px; width: 9px; height: 9px; }
    }

    export struct Line { name: string, extra: bool }

    export component Parts inherits Window {
        in property <[Line]> lines;
        in-out property <length> scrolled <=> flick.content-y;
        in property <length> room: 90px;
        in property <float> see-through: 1;
        in property <length> down;
        in property <length> aside;
        in property <length> apart;
        in property <bool> beside: true;
        in property <bool> shown: true;
        public function open-popup() { popup.show(); }
        public function close-popup() { popup.close(); }

        width: 240px;
        height: 240px;

        Area { name: "ground"; }

        // Rows that scroll with the wheel, in a part that grows and shrinks.
        Rectangle {
            x: 10px;
            y: 10px;
            width: 100px;
            height: root.room;
            clip: true;
            flick := Flickable {
                content-height: root.lines.length * 18px;
                for line[i] in root.lines: Rectangle {
                    y: i * 18px;
                    height: 16px;
                    Many { name: line.name; scrolls: i == 4; }
                    if line.extra: Many { name: line.name + " extra"; x: 30px; y: 5px; }
                }
            }
        }

        // It moves as a whole, and can be clicked while it can't be seen.
        Rectangle {
            x: 125px + root.aside;
            y: 15px + root.down;
            width: 100px;
            height: 60px;
            opacity: root.see-through;
            Many { name: "fades"; y: 0px; height: 20px; }
            Many { name: "fades too"; y: 25px; height: 20px; }
        }

        Rectangle {
            x: 125px;
            y: 100px;
            width: 100px;
            height: 40px;
            visible: root.shown;
            Many { name: "comes and goes"; }
        }

        // Things that change within such a part, while its other items stay.
        Rectangle {
            x: 125px;
            y: 160px;
            width: 100px;
            height: 70px;
            Many { name: "stays"; y: 0px; height: 20px; }
            Area { name: "jumps"; x: -root.apart; y: 25px; width: 14px; height: 12px; }
            Rectangle {
                x: 20px;
                y: 45px;
                width: 60px;
                height: 20px;
                opacity: root.see-through;
                Area { name: "fades there"; x: 70px; width: 25px; }
            }
        }

        // They lie on top of one another.
        for i in 3: Many {
            name: "pile " + i;
            x: 20px + i * 5px;
            y: 130px + i * 4px;
            width: 100px;
            height: 20px;
            z: Math.mod(i * 2, 3);
        }

        if root.beside: Many { name: "conditional"; x: 20px; y: 180px; width: 100px; height: 20px; }

        popup := PopupWindow {
            x: 60px;
            y: 50px;
            width: 100px;
            height: 80px;
            close-policy: no-auto-close;
            Many { name: "popup"; y: 10px; height: 20px; }
            Many { name: "popup too"; y: 40px; height: 20px; }
        }
    }
}

const SIDE: u32 = 240;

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

struct Shown {
    ui: Parts,
    lines: Rc<VecModel<Line>>,
    window: Rc<MinimalSoftwareWindow>,
    seen: Rc<RefCell<Vec<String>>>,
}

impl Shown {
    fn new(kind: RepaintBufferType) -> Self {
        let _ = slint::platform::set_platform(Box::new(Headless));
        let window = MinimalSoftwareWindow::new(kind);
        window.set_size(slint::PhysicalSize::new(SIDE, SIDE));
        NEXT.set(Some(window.clone()));
        let ui = Parts::new().unwrap();
        let lines = Rc::new(VecModel::from_iter((0..12).map(line)));
        ui.set_lines(ModelRc::from(lines.clone()));
        let seen = Rc::new(RefCell::new(Vec::new()));
        ui.global::<Seen>().on_seen({
            let seen = seen.clone();
            move |what, more| seen.borrow_mut().push(format!("{what} {more}"))
        });
        ui.show().unwrap();
        Self {
            ui,
            lines,
            window,
            seen,
        }
    }
}

fn line(n: u32) -> Line {
    Line {
        name: format!("row {n}").into(),
        extra: n % 4 == 1,
    }
}

/// Always the same numbers for the same seed.
struct Random(u64);

impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 20) % u64::from(end)) as u32
    }
}

/// Something that happens to a window, and what it is.
type Step = (String, Rc<dyn Fn(&Shown)>);

/// Something that happens to both windows, at random.
fn step(random: &mut Random, at: &mut LogicalPosition, down: &mut bool) -> Step {
    let position = LogicalPosition::new(
        random.below(SIDE * 4) as f32 / 4.,
        random.below(SIDE * 4) as f32 / 4.,
    );
    let button = PointerEventButton::Left;
    let event = |event: WindowEvent| -> Step {
        (
            format!("{event:?}"),
            Rc::new(move |s| s.ui.window().dispatch_event(event.clone())),
        )
    };
    let n = random.below(14);
    // The button doesn't stay down for long.
    let kind = if *down && n < 5 {
        60
    } else {
        random.below(100)
    };
    match kind {
        0..45 => {
            *at = position;
            event(WindowEvent::PointerMoved { position })
        }
        // A step of the hand.
        45..60 => {
            at.x = (at.x + n as f32 / 2. - 3.).clamp(0., SIDE as f32 - 1.);
            at.y = (at.y + n as f32 / 3. - 2.).clamp(0., SIDE as f32 - 1.);
            event(WindowEvent::PointerMoved { position: *at })
        }
        60..70 => {
            *down = !*down;
            let position = *at;
            event(if *down {
                WindowEvent::PointerPressed { position, button }
            } else {
                WindowEvent::PointerReleased { position, button }
            })
        }
        70..76 => event(WindowEvent::PointerScrolled {
            position: *at,
            delta_x: 0.,
            delta_y: n as f32 * 4. - 26.,
        }),
        76 => event(WindowEvent::PointerExited),
        77 => event(WindowEvent::KeyPressed {
            text: Key::Shift.into(),
        }),
        78..82 => {
            let to = -(n as f32) * 9.;
            (
                format!("scrolled to {to}"),
                Rc::new(move |s| s.ui.set_scrolled(to)),
            )
        }
        82..85 => {
            let to = n as f32 * 10.;
            (format!("room of {to}"), Rc::new(move |s| s.ui.set_room(to)))
        }
        85..88 => {
            let to = [0., 1., 0.5][n as usize % 3];
            (
                format!("opacity of {to}"),
                Rc::new(move |s| s.ui.set_see_through(to)),
            )
        }
        88..90 => {
            let to = n as f32 * 3.;
            (format!("down by {to}"), Rc::new(move |s| s.ui.set_down(to)))
        }
        90 => {
            let to = n as f32 * -2.;
            (
                format!("aside by {to}"),
                Rc::new(move |s| s.ui.set_aside(to)),
            )
        }
        91 => {
            let to = n as f32 * 7.;
            (
                format!("apart by {to}"),
                Rc::new(move |s| s.ui.set_apart(to)),
            )
        }
        92 => (
            format!("shown {}", n % 2),
            Rc::new(move |s| s.ui.set_shown(n.is_multiple_of(2))),
        ),
        93 => (
            format!("beside {}", n % 2),
            Rc::new(move |s| s.ui.set_beside(n.is_multiple_of(2))),
        ),
        94 => (
            "a row more".into(),
            Rc::new(move |s| s.lines.insert(0, line(20 + n))),
        ),
        95 => (
            "a row less".into(),
            Rc::new(|s| {
                if s.lines.row_count() > 6 {
                    s.lines.remove(2);
                }
            }),
        ),
        96 => (
            "a row changes".into(),
            Rc::new(move |s| {
                let mut line = s.lines.row_data(n as usize % 6).unwrap();
                line.extra = !line.extra;
                s.lines.set_row_data(n as usize % 6, line);
            }),
        ),
        97 if n < 5 => (
            "a popup opens".into(),
            Rc::new(|s| s.ui.invoke_open_popup()),
        ),
        _ => ("it closes".into(), Rc::new(|s| s.ui.invoke_close_popup())),
    }
}

/// What the parts of a window saw after each of many random steps.
fn run(kind: RepaintBufferType, seed: u64) -> Vec<(String, Vec<String>)> {
    let shown = Shown::new(kind);
    let mut picture = vec![Rgb8Pixel::default(); (SIDE * SIDE) as usize];
    let mut random = Random(seed);
    let (mut at, mut down) = (LogicalPosition::new(0., 0.), false);
    let steps = (0..3000).map(|_| {
        let (what, happens) = step(&mut random, &mut at, &mut down);
        CLOCK.set(CLOCK.get() + Duration::from_millis(u64::from(random.below(60))));
        happens(&shown);
        slint::platform::update_timers_and_animations();
        // Sometimes several things happen between two pictures.
        if random.below(4) > 0 {
            shown.window.draw_if_needed(|renderer| {
                renderer.render(&mut picture, SIDE as usize);
            });
        }
        (what, shown.seen.take())
    });
    steps.collect()
}

#[test]
fn an_event_reaches_the_same_parts() {
    // Each window has a thread of its own, as they would share their timers otherwise.
    let start = |kind, seed| std::thread::spawn(move || run(kind, seed));
    let pairs = (1..=8).map(|n| {
        let seed = n * 0x9E37_79B9;
        let knows = start(RepaintBufferType::ReusedBuffer, seed);
        (seed, knows, start(RepaintBufferType::NewBuffer, seed))
    });
    for (seed, knows, painted_anew) in pairs.collect::<Vec<_>>() {
        let (knows, painted_anew) = (knows.join().unwrap(), painted_anew.join().unwrap());
        let reached = painted_anew.iter().filter(|(_, seen)| !seen.is_empty());
        let reached = reached.count();
        assert!(reached > 1000, "only {reached} steps reached a part");
        for (n, (a, b)) in knows.iter().zip(&painted_anew).enumerate() {
            let last = || knows[n.saturating_sub(8)..=n].iter().map(|(what, _)| what);
            assert_eq!(
                a,
                b,
                "step {n} of seed {seed}, after: {:#?}",
                last().collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn a_part_that_moved_since_the_last_picture_gets_the_event() {
    let shown = Shown::new(RepaintBufferType::ReusedBuffer);
    let mut picture = vec![Rgb8Pixel::default(); (SIDE * SIDE) as usize];
    let mut paint = || {
        shown.window.request_redraw();
        shown.window.draw_if_needed(|renderer| {
            renderer.render(&mut picture, SIDE as usize);
        });
    };
    let seen_at = |x, y| {
        let position = LogicalPosition::new(x, y);
        shown.seen.take();
        shown
            .ui
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        shown.seen.take().join(", ")
    };
    // A part is only known after its second visit.
    shown.ui.set_beside(false);
    (0..3).for_each(|_| paint());
    assert!(!seen_at(41., 191.).contains("jumps"));

    // Out of everything that was around it, and it isn't painted there yet.
    shown.ui.set_apart(91.);
    assert!(seen_at(41., 191.).contains("jumps"));
    shown.ui.set_apart(0.);
    assert!(seen_at(42., 191.).contains("jumps out"));
    assert!(!seen_at(41., 191.).contains("jumps"));
    assert!(seen_at(130., 190.).contains("jumps"));
}
