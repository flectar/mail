//! New events made in the hours of the day and week views (#2181): a mouse
//! marks their time, and a double click or a held finger asks for an hour.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, SharedString};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    import { CalendarTimedBlock, CalendarWeekDay } from "../ui/models.slint";
    import { FunctionalCalendarView } from "../ui/components/calendar.slint";
    import { AppTheme } from "../ui/design-system.slint";
    export { DateTimeFields } from "../ui/components/date-time-fields.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export component HoursHarness inherits Window {
        preferred-width: 900px;
        preferred-height: 720px;
        in property <[CalendarWeekDay]> days;
        in property <[CalendarTimedBlock]> blocks;
        in property <string> view-mode: "week";
        in property <bool> dark;
        // What the calendar asked for, such as "2026-12-14 600 660".
        callback asked(string);
        init => { Palette.color-scheme = ColorScheme.light; }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        FunctionalCalendarView {
            width: parent.width;
            height: parent.height;
            view-mode: root.view-mode;
            sidebar-collapsed: true;
            month-title: "December 2026";
            period-title: "Dec 14 – 20, 2026";
            week-days: root.days;
            timed-blocks: root.blocks;
            background-color: AppTheme.surface;
            surface-color: AppTheme.surface;
            ui-border-color: AppTheme.border;
            subtle-border-color: AppTheme.border-subtle;
            title-color: AppTheme.heading;
            body-color: AppTheme.body;
            secondary-color: AppTheme.secondary;
            muted-color: AppTheme.muted;
            control-color: AppTheme.control-bg;
            control-hover-color: AppTheme.muted-control-bg;
            accent-color: AppTheme.accent;
            accent-background: AppTheme.accent-soft;
            new-event-at(date, from, to) => { root.asked(date + " " + from + " " + to); }
            select-date(date) => { root.asked("select " + date); }
        }
    }
}

thread_local!(static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) });

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

fn days(first: i32) -> ModelRc<CalendarWeekDay> {
    let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let days: Vec<_> = (0..7)
        .map(|index| CalendarWeekDay {
            weekday: names[index as usize].into(),
            day: (first + index).to_string().into(),
            iso_date: format!("2026-12-{}", first + index).into(),
            date_label: format!("December {}", first + index).into(),
            ..Default::default()
        })
        .collect();
    ModelRc::from(&*days)
}

/// An event on Monday from 10:00 to 11:30, or an hour later.
fn blocks(later: bool) -> ModelRc<CalendarTimedBlock> {
    let start = if later { 660 } else { 600 };
    let mut block = CalendarTimedBlock {
        start_minutes: start,
        end_minutes: start + 90,
        lanes: 1,
        lane_span: 1,
        ..Default::default()
    };
    block.event.title = "Planning".into();
    block.event.color = slint::Color::from_rgb_u8(0x42, 0x85, 0xf4);
    ModelRc::from([block])
}

struct Page {
    ui: HoursHarness,
    window: Rc<MinimalSoftwareWindow>,
    asked: Rc<RefCell<Vec<String>>>,
}

/// Where the event is in the window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Page {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = HoursHarness::new().unwrap();
        ui.global::<MotionSettings>().set_enabled(false);
        ui.global::<DateTimeFields>()
            .on_format_time(|minutes, _| format!("{:02}:{:02}", minutes / 60, minutes % 60).into());
        ui.set_days(days(14));
        ui.set_blocks(blocks(false));
        let asked = Rc::new(RefCell::new(Vec::new()));
        let heard = asked.clone();
        ui.on_asked(move |what| heard.borrow_mut().push(what.to_string()));
        ui.window().set_size(slint::PhysicalSize::new(900, 720));
        ui.show().unwrap();
        let page = Self { ui, window, asked };
        page.wait(20);
        page.draw(None);
        page
    }

    fn draw(&self, name: Option<&str>) {
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            let size = self.window.size();
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            renderer.render(&mut pixels, size.width as usize);
            if let Some(name) = name
                && let Some(folder) = std::env::var_os("FLECTAR_NEW_EVENT_SCREENSHOT_DIR")
            {
                let folder = std::path::PathBuf::from(folder);
                std::fs::create_dir_all(&folder).unwrap();
                let bytes: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                let file = folder.join(format!("{name}.png"));
                let color = image::ColorType::Rgb8;
                image::save_buffer(file, &bytes, size.width, size.height, color).unwrap();
            }
        });
    }

    fn wait(&self, milliseconds: u64) {
        for _ in 0..milliseconds.div_ceil(10) {
            CLOCK.set(CLOCK.get() + Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
        }
    }

    fn event(&self) -> Place {
        let inner = WindowInner::from_pub(self.ui.window());
        let item = ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                let label = item.accessible_string_property(AccessibleStringProperty::Label);
                if label.as_deref() == Some("View details for Planning") {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .expect("no event");
        let place = item.geometry();
        let start = item.map_to_window(place.origin);
        Place {
            x: start.x,
            y: start.y,
            width: place.size.width,
            height: place.size.height,
        }
    }

    /// What the marked time says.
    fn mark(&self) -> Option<String> {
        let inner = WindowInner::from_pub(self.ui.window());
        ItemRc::new_root(inner.component()).visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            // The title of the week has such a dash too.
            match label.filter(|label| label.contains("– ") && !label.contains("Dec")) {
                Some(label) if item.accessible_role() == AccessibleRole::Text => {
                    ControlFlow::Break(label.to_string())
                }
                _ => ControlFlow::Continue(()),
            }
        })
    }

    /// The middle of a day at these minutes, measured from the event, which
    /// starts at 10:00 on the first day.
    fn at(&self, day: usize, minutes: f32) -> LogicalPosition {
        let event = self.event();
        LogicalPosition::new(
            event.x + event.width / 2. + day as f32 * (event.width + 10.),
            event.y + (minutes - 600.) / 90. * event.height,
        )
    }

    fn mouse(&self, event: WindowEvent) {
        self.ui.window().dispatch_event(event);
        slint::platform::update_timers_and_animations();
    }

    fn press(&self, position: LogicalPosition) {
        let button = PointerEventButton::Left;
        self.mouse(WindowEvent::PointerMoved { position });
        self.mouse(WindowEvent::PointerPressed { position, button });
    }

    fn to(&self, position: LogicalPosition) {
        self.mouse(WindowEvent::PointerMoved { position });
    }

    fn release(&self, position: LogicalPosition) {
        let button = PointerEventButton::Left;
        self.mouse(WindowEvent::PointerReleased { position, button });
        self.wait(20);
    }

    fn drag(&self, start: LogicalPosition, end: LogicalPosition) {
        self.press(start);
        self.to(LogicalPosition::new(end.x, (start.y + end.y) / 2.));
        self.to(end);
        self.release(end);
        // The next press is no double click.
        self.wait(1000);
    }

    fn touch(&self, at: LogicalPosition, phase: TouchPhase) {
        self.mouse(WindowEvent::internal(InternalEvent::Touch {
            id: 0,
            position: LogicalPoint::new(at.x, at.y),
            phase,
            event_time: None,
            history: Default::default(),
        }));
    }

    fn key(&self, key: Key) {
        let text = SharedString::from(key);
        self.mouse(WindowEvent::KeyPressed { text: text.clone() });
        self.mouse(WindowEvent::KeyReleased { text });
    }

    fn asked(&self) -> Vec<String> {
        self.asked.take()
    }
}

fn moved(at: LogicalPosition, by: f32) -> LogicalPosition {
    LogicalPosition::new(at.x, at.y + by)
}

/// The quarters a drag covers, down or up, in the day it began in. The form
/// opens as the mouse lets go.
#[test]
fn a_drag_marks_the_time_of_a_new_event() {
    let page = Page::new();
    page.press(page.at(2, 727.));
    page.to(page.at(2, 760.));
    page.to(page.at(2, 806.));
    page.draw(Some("marked-light"));
    page.ui.set_dark(true);
    page.wait(20);
    page.draw(Some("marked-dark"));
    page.ui.set_dark(false);
    assert!(page.asked().is_empty());
    page.release(page.at(2, 806.));
    assert_eq!(page.asked(), ["2026-12-16 720 810"]);
    page.wait(1000);

    page.drag(page.at(1, 806.), page.at(1, 727.));
    assert_eq!(page.asked(), ["2026-12-15 720 810"]);
    // Another day under the pointer changes nothing.
    page.drag(page.at(1, 720.), page.at(4, 780.));
    assert_eq!(page.asked(), ["2026-12-15 720 780"]);

    page.ui.set_view_mode("day".into());
    page.wait(20);
    page.draw(None);
    let at = page.at(0, 725.);
    page.drag(at, page.at(0, 780.));
    assert_eq!(page.asked(), ["2026-12-14 720 780"]);
    // A click selects nothing there, as it is the day that shows.
    page.press(at);
    page.release(at);
    assert!(page.asked().is_empty());
}

#[test]
fn a_low_mark_shows_the_end_when_both_times_do_not_fit() {
    let page = Page::new();
    let marked = |from: f32, to: f32| {
        page.press(page.at(2, from));
        page.to(page.at(2, (from + to) / 2.));
        page.to(page.at(2, to));
        let text = page.mark();
        page.key(Key::Escape);
        page.release(page.at(2, to));
        page.wait(1000);
        text.expect("no mark")
    };
    assert_eq!(marked(727., 746.), "12:00 – 12:30");
    page.ui
        .global::<DateTimeFields>()
        .on_format_time(|minutes, _| {
            format!("{}:{:02} in the day", minutes / 60, minutes % 60).into()
        });
    assert_eq!(marked(727., 746.), "– 12:30 in the day");
    assert_eq!(
        marked(727., 836.),
        "12:00 in the day – 14:00 in the day",
        "a high mark has lines for both"
    );
}

/// A mouse that slips by up to 8 px still clicks, which selects the day, and
/// an event under it takes its press for itself.
#[test]
fn a_short_slip_stays_a_click() {
    let page = Page::new();
    let at = page.at(3, 730.);
    for by in [0., 5., -7., 8.] {
        page.drag(at, moved(at, by));
        assert_eq!(page.asked(), ["select 2026-12-17"], "{by} px");
    }
    page.drag(at, moved(at, 9.));
    assert_eq!(page.asked(), ["2026-12-17 720 735"]);
    // To the side there is no time to mark.
    page.drag(at, LogicalPosition::new(at.x + 30., at.y));
    assert_eq!(page.asked(), ["select 2026-12-17"]);
    page.drag(page.at(0, 640.), page.at(0, 760.));
    assert!(page.asked().is_empty());
}

/// Escape, another button and a change to another week end a drag, and
/// nothing opens, also not as the mouse lets go.
#[test]
fn a_drag_that_is_given_up_leaves_nothing() {
    let page = Page::new();
    let (start, end) = (page.at(2, 720.), page.at(2, 800.));
    page.press(start);
    page.to(end);
    page.key(Key::Escape);
    page.to(moved(end, 20.));
    page.release(end);
    assert!(page.asked().is_empty());
    page.wait(1000);

    page.press(start);
    page.to(end);
    let button = PointerEventButton::Right;
    let position = end;
    page.mouse(WindowEvent::PointerPressed { position, button });
    page.mouse(WindowEvent::PointerReleased { position, button });
    page.release(end);
    assert!(page.asked().is_empty());
    page.wait(1000);

    page.press(start);
    page.to(end);
    page.ui.set_days(days(21));
    page.wait(20);
    page.to(moved(end, 20.));
    page.release(end);
    assert!(page.asked().is_empty());
}

/// A sync lists the events and days anew while a time is being marked. The
/// mark stays, and the hours stay where they are.
#[test]
fn a_sync_keeps_what_is_being_marked() {
    let page = Page::new();
    let (start, end) = (page.at(2, 720.), page.at(2, 780.));
    let before = page.event();
    page.press(start);
    page.to(page.at(2, 760.));
    page.ui.set_blocks(blocks(true));
    page.ui.set_days(days(14));
    page.wait(50);
    page.draw(Some("marked-after-a-sync"));
    // The event is an hour later now.
    let hour = before.height / 1.5;
    let after = page.event();
    assert!((after.y - before.y - hour).abs() < 0.5, "{after:?}");
    page.to(end);
    page.release(end);
    assert_eq!(page.asked(), ["2026-12-16 720 780"]);
}

/// The hours count from where they are scrolled to, and scroll on while the
/// pointer rests at their edge, up to the end of the day.
#[test]
fn the_hours_scroll_under_a_drag() {
    let page = Page::new();
    let before = page.event().y;
    let position = page.at(2, 720.);
    page.mouse(WindowEvent::PointerScrolled {
        position,
        delta_x: 0.,
        delta_y: -120.,
    });
    page.wait(500);
    assert!(page.event().y < before - 50.);
    page.drag(page.at(2, 900.), page.at(2, 960.));
    assert_eq!(page.asked(), ["2026-12-16 900 960"]);

    let start = page.at(2, 900.);
    page.press(start);
    let edge = LogicalPosition::new(start.x, 715.);
    page.to(edge);
    page.wait(3000);
    page.draw(Some("marked-to-midnight"));
    page.release(edge);
    assert_eq!(page.asked(), ["2026-12-16 900 1440"]);
    page.wait(1000);

    // And back up to the day's start.
    let start = LogicalPosition::new(start.x, 400.);
    page.press(start);
    let edge = LogicalPosition::new(start.x, 120.);
    page.to(edge);
    page.wait(4000);
    page.release(edge);
    let asked = page.asked();
    assert!(asked[0].starts_with("2026-12-16 0 "), "{asked:?}");
}

/// A double click asks for an hour from the half hour under it, and so does a
/// finger that holds still. One that moves scrolls and marks nothing.
#[test]
fn a_double_click_or_a_held_finger_asks_for_an_hour() {
    let page = Page::new();
    let at = page.at(5, 765.);
    for _ in 0..2 {
        page.press(at);
        page.release(at);
    }
    assert_eq!(page.asked().last().unwrap(), "2026-12-19 750 810");
    page.wait(1000);

    page.touch(at, TouchPhase::Started);
    page.wait(900);
    assert_eq!(page.asked(), ["2026-12-19 750 810"]);
    page.touch(at, TouchPhase::Ended);
    page.wait(1000);
    assert!(page.asked().is_empty());

    let before = page.event().y;
    page.touch(at, TouchPhase::Started);
    page.wait(20);
    for step in 1..=10 {
        page.touch(moved(at, -12. * step as f32), TouchPhase::Moved);
        page.wait(20);
    }
    page.wait(600);
    page.touch(moved(at, -120.), TouchPhase::Ended);
    page.wait(1000);
    assert!(page.event().y < before - 50.);
    assert!(page.asked().is_empty());
}
