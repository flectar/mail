//! The calendar's month on a phone: a grid of the days with the chosen day's events
//! below it, which scroll by themselves. A phone held sideways has no room for both.
//! There they scroll together, and the bars above them slide away as over the agenda.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::Cell, ops::ControlFlow, ops::Range, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { CalendarAgendaRow, CalendarDay, CalendarEventRow } from "../ui/models.slint";
    export { PageTop } from "../ui/components/back-to-top.slint";
    import { FunctionalCalendarView } from "../ui/components/calendar.slint";
    import { MotionSettings } from "../ui/design-system.slint";

    export component Month inherits Window {
        in property <[CalendarDay]> days;
        in property <[CalendarEventRow]> events;
        in property <string> view: "month";
        in property <[CalendarAgendaRow]> agenda;
        in property <float> agenda-start;
        in-out property <int> refreshes;
        // The bars above the month, and the app's navigation, which slides away with them.
        out property <length> covered-above: calendar.bars-hidden ? 0px : 112px;
        out property <length> covered-below: calendar.bars-hidden ? 0px : 80px;
        init => { MotionSettings.enabled = false; }

        calendar := FunctionalCalendarView {
            width: parent.width;
            height: parent.height;
            compact: true;
            view-mode: root.view;
            agenda-rows: root.agenda;
            agenda-event-count: root.agenda.length;
            agenda-anchor: root.agenda-start;
            month-title: "December 2026";
            month-days: root.days;
            selected-day-events: root.events;
            selected-date-has-events: true;
            navigation-height: 80px;
            navigation-cover: root.covered-below;
            refresh => { root.refreshes += 1; }
        }
    }
}

const FIRST_DAY: &str = "calendar-day-1";
const LAST_DAY: &str = "calendar-day-42";
const LAST_EVENT: &str = "View details for Event 3";

fn events(count: i32) -> ModelRc<CalendarEventRow> {
    ModelRc::new(VecModel::from_iter((1..=count).map(|id| {
        CalendarEventRow {
            id,
            title: slint::format!("Event {id}"),
            detail: "09:00 – 10:00".into(),
            ..Default::default()
        }
    })))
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

struct Phone {
    ui: Month,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Phone {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = Month::new().unwrap();
        ui.set_events(events(3));
        ui.set_days(ModelRc::new(VecModel::from_iter((1..=42).map(|day| {
            CalendarDay {
                day: slint::format!("{day}"),
                iso_date: slint::format!("{day}"),
                ..Default::default()
            }
        }))));
        ui.show().unwrap();
        Self { ui, window, clock }
    }

    /// Turns or changes the phone, whose page is this large without the status bar.
    fn page(&self, width: u32, height: u32) {
        self.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
        self.advance(1000);
    }

    fn advance(&self, ms: u64) {
        self.clock.set(self.clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        let size = self.window.size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
    }

    /// A finger that comes down at `y`, moves up by `by`, rests and lifts.
    fn drag(&self, y: f32, by: f32) {
        self.swipe(y, by, 600);
        self.advance(1000);
    }

    /// One that rests that long before it lifts. The page glides on after a swipe
    /// without a rest.
    fn swipe(&self, y: f32, by: f32, rest: u64) {
        let touch = |moved: f32, phase| {
            self.window
                .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                    id: 0,
                    position: LogicalPoint::new(200.0, y - moved),
                    phase,
                    event_time: None,
                    history: Default::default(),
                }));
        };
        touch(0.0, TouchPhase::Started);
        for step in 1..=10 {
            self.advance(16);
            touch(by * step as f32 / 10.0, TouchPhase::Moved);
        }
        if rest > 0 {
            self.advance(rest);
            touch(by, TouchPhase::Moved);
        }
        touch(by, TouchPhase::Ended);
    }

    /// Asks for the page's top, as a tap on the open tab does.
    fn back_to_top(&self) {
        let top = self.ui.global::<PageTop>();
        top.set_page("calendar".into());
        top.set_requests(top.get_requests() + 1);
        for _ in 0..200 {
            self.advance(16);
        }
    }

    /// From where to where the item with this id or label is on the screen.
    fn place(&self, name: &str) -> Range<f32> {
        let root = ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component());
        let item = root
            .visit_descendants(|item| {
                let named = |property| {
                    item.accessible_string_property(property)
                        .is_some_and(|value| value == name)
                };
                if named(AccessibleStringProperty::Id) || named(AccessibleStringProperty::Label) {
                    return ControlFlow::Break(item.clone());
                }
                ControlFlow::Continue(())
            })
            .unwrap_or_else(|| panic!("no {name}"));
        let geometry = item.geometry();
        let start = item.map_to_window(geometry.origin).y;
        start..start + geometry.height()
    }

    /// Whether it shows whole, clear of the bars and the navigation.
    fn shows(&self, name: &str) -> bool {
        let place = self.place(name);
        let end = self.window.size().height as f32 - self.ui.get_covered_below();
        place.start >= self.ui.get_covered_above() && place.end <= end
    }
}

#[test]
fn a_phone_held_sideways_scrolls_to_every_week_and_event() {
    let phone = Phone::new();
    for (width, height) in [(640, 336), (914, 387)] {
        phone.page(width, height);
        assert!(phone.shows(FIRST_DAY), "{width} x {height}");
        for last in [LAST_DAY, LAST_EVENT] {
            assert!(!phone.shows(last), "{last} on {width} x {height}");
            for _ in 0..5 {
                if !phone.shows(last) {
                    phone.drag(200.0, 100.0);
                }
            }
            let place = phone.place(last);
            assert!(phone.shows(last), "{last} on {width} x {height}: {place:?}");
        }
        assert_eq!(phone.ui.get_covered_above(), 0.0, "the bars are away");

        // Back at the top, a pull checks the calendars. On the way there it doesn't.
        phone.drag(140.0, -60.0);
        assert_eq!(phone.ui.get_covered_above(), 112.0, "the bars are back");
        for _ in 0..5 {
            phone.drag(140.0, -120.0);
        }
        assert!(phone.shows(FIRST_DAY), "{width} x {height}");
        phone.ui.set_refreshes(0);
        phone.drag(140.0, -190.0);
        assert_eq!(phone.ui.get_refreshes(), 1, "{width} x {height}");
    }
}

/// Scrolled to its end, the month goes along with an end that moves up, for a day with
/// fewer events and once the phone stands upright again.
#[test]
fn a_month_that_gets_shorter_shows_its_end() {
    let phone = Phone::new();
    phone.page(914, 387);
    for _ in 0..5 {
        phone.drag(200.0, 100.0);
    }
    let end = phone.place(LAST_EVENT).end;
    phone.ui.set_events(events(1));
    phone.advance(1000);
    let last = phone.place("View details for Event 1").end;
    assert!((last - end).abs() < 0.5, "{last} instead of {end}");

    phone.page(411, 836);
    for day in [FIRST_DAY, LAST_DAY] {
        assert!(phone.shows(day), "{day}: {:?}", phone.place(day));
    }
}

#[test]
fn a_month_with_room_below_it_stays_where_it_is() {
    let phone = Phone::new();
    // A phone of 360 by 640 dp and one of 411 by 860, held upright.
    for (width, height) in [(360, 616), (411, 836)] {
        phone.page(width, height);
        let what = format!("{width} x {height}");
        assert!(phone.shows(LAST_DAY), "{what}");
        let (day, event) = (phone.place(LAST_DAY), phone.place(LAST_EVENT));
        phone.drag(300.0, 100.0);
        assert_eq!(phone.place(LAST_DAY), day, "{what}");
        assert_eq!(phone.place(LAST_EVENT), event, "{what}");
        phone.drag(480.0, 60.0);
        assert_eq!(phone.place(LAST_DAY), day, "{what}");
        assert!(phone.place(LAST_EVENT).start < event.start, "{what}");
        assert_eq!(phone.ui.get_covered_above(), 112.0, "{what}");
        phone.drag(480.0, -60.0);
    }
}

/// The page still glides as the finger that sent it on its way taps the open tab.
#[test]
fn a_gliding_page_stays_at_the_top_it_is_sent_to() {
    let phone = Phone::new();
    let after_a_glide = |name: &str, y: f32| {
        let top = phone.place(name).start;
        for by in [100.0, -60.0] {
            phone.drag(y, 100.0);
            phone.swipe(y, by, 0);
            phone.advance(16);
            let start = phone.place(name).start;
            phone.advance(48);
            let on_its_way = phone.place(name).start;
            assert!((on_its_way - start).abs() > 5.0, "{name} glides after {by}");
            phone.back_to_top();
            assert_eq!(phone.place(name).start, top, "{name} after {by}");
        }
    };
    phone.page(914, 387);
    phone.ui.set_events(events(12));
    after_a_glide(FIRST_DAY, 200.0);
    phone.page(411, 836);
    after_a_glide("View details for Event 1", 480.0);

    // The agenda goes back to its day, which has others above it.
    phone
        .ui
        .set_agenda(ModelRc::new(VecModel::from_iter((0..60).map(|id| {
            CalendarAgendaRow {
                key: slint::format!("{id}"),
                kind: "event".into(),
                offset: id as f32 * 68.0,
                event: CalendarEventRow {
                    id,
                    title: slint::format!("Meeting {id}"),
                    ..Default::default()
                },
                ..Default::default()
            }
        }))));
    phone.ui.set_agenda_start(20.0 * 68.0);
    phone.ui.set_view("agenda".into());
    phone.advance(16);
    phone.back_to_top();
    after_a_glide("Meeting 20", 480.0);
}
