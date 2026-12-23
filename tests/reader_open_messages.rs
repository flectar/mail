//! Messages kept open beside the one being read are painted in parts, as
//! they come into view (#1398). The mail view has one pane for wide and one
//! for narrow windows, and only the one on screen may say which part that is.
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailReader, OpenMessages, ThreadMessageRow } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component OpenMessagesHarness inherits Window {
        in property <bool> mail: true;
        preferred-width: 1200px;
        preferred-height: 600px;

        // As in the app, leaving Mail drops its view.
        if root.mail : MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail-sidebar-collapsed: true;
            has-selected: true;
            // The same width at which the app turns to one pane.
            compact: root.width < 980px;
            compact-page: "message";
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

/// A wide window, and one that shows a single pane as on a phone.
const WIDE: (u32, u32) = (1200, 600);
const NARROW: (u32, u32) = (420, 700);

/// How tall the body of a kept message is.
const BODY: f32 = 6000.0;

struct Harness {
    ui: OpenMessagesHarness,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    /// The part of the open message in view, as the reader reports it.
    view: Rc<Cell<(f32, f32)>>,
    /// The part of each kept message in view, as last reported.
    parts: Rc<RefCell<HashMap<i32, (f32, f32)>>>,
}

impl Harness {
    /// The first message open, `aspect` times as tall as it is wide, and
    /// `kept` long ones kept open after it.
    fn new(size: (u32, u32), aspect: f32, kept: i32) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = OpenMessagesHarness::new().unwrap();
        let reader = ui.global::<ReaderUi>();
        let view = Rc::new(Cell::new((f32::NAN, f32::NAN)));
        let seen = view.clone();
        reader.on_email_scroll(move |y, height| seen.set((y, height)));
        let parts = Rc::new(RefCell::new(HashMap::new()));
        let reported = parts.clone();
        ui.global::<OpenMessages>()
            .on_region(move |index, start, height| {
                reported.borrow_mut().insert(index, (start, height));
            });
        let rows = (0..=kept)
            .map(|index| ThreadMessageRow {
                index,
                selected: index == 0,
                open: index > 0,
                body_extra: if index > 0 { BODY } else { 0.0 },
                extra_above: (index - 1).max(0) as f32 * BODY,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        reader.set_thread_messages(ModelRc::new(VecModel::from(rows)));
        reader.set_email_content_aspect(aspect);
        ui.global::<EmailReader>().set_message_id(1);
        ui.window()
            .set_size(slint::PhysicalSize::new(size.0, size.1));
        ui.show().unwrap();
        let harness = Self {
            ui,
            window,
            clock,
            view,
            parts,
        };
        harness.resize(size);
        harness
    }

    fn draw(&self, ms: u64) -> Vec<Rgb8Pixel> {
        let size = self.ui.window().size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.clock.set(self.clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    }

    fn settle(&self) {
        for ms in [40, 40, 40, 40, 80, 500, 500] {
            self.draw(ms);
        }
    }

    fn resize(&self, (width, height): (u32, u32)) {
        self.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
        self.settle();
    }

    fn wheel(&self, delta_y: f32) {
        let size = self.ui.window().size();
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(size.width as f32 - 100.0, 380.0),
                delta_x: 0.0,
                delta_y,
            });
        self.settle();
    }

    fn part(&self, index: i32) -> (f32, f32) {
        self.parts
            .borrow()
            .get(&index)
            .copied()
            .unwrap_or((0.0, 0.0))
    }

    /// Scroll until a kept message has come into view from below, and give
    /// where its body starts, measured like `view`.
    fn body_top(&self, index: i32) -> f32 {
        for _ in 0..400 {
            let (start, height) = self.part(index);
            if start == 0.0 && height > 0.0 {
                let (y, visible) = self.view.get();
                assert!(height < visible, "it came in from below");
                return y + visible - height;
            }
            self.wheel(-100.0);
        }
        panic!("message {index} never came into view");
    }

    /// The kept message at `index`, whose body starts at `top`, has the part
    /// on screen painted, and nothing painted when none of it is.
    #[track_caller]
    fn assert_in_view(&self, index: i32, top: f32) {
        let (y, visible) = self.view.get();
        let start = (y - top).clamp(0.0, BODY);
        let end = (y + visible - top).clamp(0.0, BODY);
        let (at, height) = self.part(index);
        if start == end {
            assert_eq!(height, 0.0, "message {index} is out of view");
            return;
        }
        assert!(
            (at - start).abs() < 1.0 && (at + height - end).abs() < 1.0,
            "message {index} shows {start} to {end}, but {at} to {} is painted",
            at + height
        );
    }
}

/// Scroll through a message step by step, in one jump, and back.
fn scroll_through(size: (u32, u32)) {
    let h = Harness::new(size, 1.5, 1);
    let top = h.body_top(1);
    for delta in [
        -100.0, -100.0, -400.0, -400.0, -400.0, -3000.0, 120.0, 2000.0, -20000.0, 60.0,
    ] {
        h.wheel(delta);
        h.assert_in_view(1, top);
        assert!(h.part(1).1 > 0.0, "it is in view");
    }
}

#[test]
fn a_kept_message_is_painted_where_it_is_scrolled_to() {
    scroll_through(WIDE);
}

#[test]
fn a_kept_message_is_painted_in_a_narrow_window() {
    scroll_through(NARROW);
}

#[test]
fn each_of_several_kept_messages_is_painted_where_it_is_in_view() {
    let h = Harness::new(WIDE, 1.5, 3);
    let tops = [1, 2, 3].map(|index| h.body_top(index));
    for delta in [0.0, -700.0, 5800.0, -300.0, 6100.0, 900.0] {
        h.wheel(delta);
        for (index, top) in (1..).zip(tops) {
            h.assert_in_view(index, top);
        }
    }
}

#[test]
fn a_kept_message_stays_painted_as_the_window_changes() {
    let h = Harness::new(WIDE, 1.5, 1);
    let top = h.body_top(1);
    h.wheel(-2000.0);
    h.assert_in_view(1, top);
    h.resize((1200, 1000));
    h.assert_in_view(1, top);
    assert!(h.part(1).1 > 600.0, "a taller window shows more");

    // The narrow window has a pane of its own. The open message above has
    // another height there, so its place is measured again.
    h.resize(NARROW);
    h.wheel(20000.0);
    let narrow = h.body_top(1);
    h.wheel(-1500.0);
    h.assert_in_view(1, narrow);
    assert!(h.part(1).0 > 0.0, "it is scrolled past its start");

    h.resize(WIDE);
    h.wheel(-300.0);
    h.assert_in_view(1, top);
    assert!(h.part(1).0 > 0.0, "it is still scrolled past its start");
}

#[test]
fn a_kept_message_in_view_is_painted_after_coming_back_to_mail() {
    // Under a short message it is in view without scrolling.
    let h = Harness::new(WIDE, 0.2, 1);
    let before = h.part(1);
    assert!(before.0 == 0.0 && before.1 > 0.0, "it is in view");
    h.ui.set_mail(false);
    h.settle();
    h.parts.borrow_mut().clear();
    h.ui.set_mail(true);
    h.settle();
    assert_eq!(h.part(1), before);
}

#[test]
fn the_open_message_is_in_view_after_coming_back_to_mail() {
    let h = Harness::new(WIDE, 3.0, 0);
    let reader = h.ui.global::<ReaderUi>();
    // The last message of a long conversation, far below the first one.
    let rows = (0..20)
        .map(|index| ThreadMessageRow {
            index,
            selected: index == 19,
            ..Default::default()
        })
        .collect::<Vec<_>>();
    reader.set_thread_messages(ModelRc::new(VecModel::from(rows)));
    reader.set_selected_thread_index(19);
    for size in [WIDE, NARROW] {
        h.resize(size);
        let before = h.view.get();
        assert!(before.0 > -300.0, "its body starts at {}", -before.0);
        h.ui.set_mail(false);
        h.settle();
        h.view.set((f32::NAN, f32::NAN));
        h.ui.set_mail(true);
        h.draw(0);
        assert_eq!(h.view.get(), before, "in the first picture");
        h.settle();
        assert_eq!(h.view.get(), before);
    }
}

#[test]
fn another_message_shows_at_once_with_its_scroll_bar() {
    let h = Harness::new(WIDE, 1.5, 0);
    h.ui.global::<EmailReader>().set_message_id(2);
    h.ui.global::<ReaderUi>().set_email_content_aspect(3.0);
    h.draw(16);
    h.window.request_redraw();
    let soon = h.draw(16);
    h.window.request_redraw();
    assert!(h.draw(500) == soon, "the reader still changed");
}
