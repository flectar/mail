//! The days and events of the day, week and month views from the keyboard
//! (#2223), as a screen reader is told of them.
use chrono::{Datelike, Days, NaiveDate};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty as Property};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::LogicalPoint;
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

#[path = "../src/calendar_grid_keys.rs"]
mod calendar_grid_keys;
#[path = "../src/date_fields.rs"]
#[allow(dead_code, reason = "the fields have tests of their own")]
mod date_fields;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    import { FunctionalCalendarView } from "../ui/components/calendar.slint";
    import { AppTheme } from "../ui/design-system.slint";
    export { CalendarBar, CalendarDay, CalendarEventRow, CalendarGrid, CalendarMove, CalendarStop, CalendarStopKind, CalendarTimedBlock, CalendarWeekDay } from "../ui/models.slint";
    import { CalendarBar, CalendarDay, CalendarEventRow, CalendarTimedBlock, CalendarWeekDay } from "../ui/models.slint";
    export { CalendarKeys } from "../ui/components/calendar-keys.slint";
    export { DateStep, DateTimeFields } from "../ui/components/date-time-fields.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export component GridHarness inherits Window {
        in property <[CalendarWeekDay]> week;
        in property <[CalendarBar]> bars;
        in property <int> lanes;
        in property <[CalendarTimedBlock]> blocks;
        in property <[CalendarDay]> month;
        in property <[CalendarBar]> month-bars;
        in property <[int]> month-lanes;
        in property <[CalendarEventRow]> day-events;
        in property <string> selected;
        in property <string> view-mode: "week";
        in property <bool> compact;
        in property <bool> dark;
        // What the calendar asked for, such as "select 2026-12-15".
        callback asked(string);
        init => { Palette.color-scheme = ColorScheme.light; }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        FunctionalCalendarView {
            width: parent.width;
            height: parent.height;
            active: true;
            compact: root.compact;
            view-mode: root.view-mode;
            sidebar-collapsed: true;
            month-title: "December 2026";
            period-title: root.view-mode == "month" ? "December 2026" : "Dec 14 – 20, 2026";
            selected-date-label: root.selected;
            selected-date: root.selected;
            week-days: root.week;
            week-bars: root.bars;
            week-lanes: root.lanes;
            timed-blocks: root.blocks;
            month-days: root.month;
            month-bars: root.month-bars;
            month-row-lanes: root.month-lanes;
            selected-day-events: root.day-events;
            selected-date-has-events: root.day-events.length > 0;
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
            select-date(date) => { root.asked("select " + date); }
            delete-event(id, date) => { root.asked("delete " + id + " " + date); }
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

fn december(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
}

/// An event from this day on. It lasts so many days, or an hour from `start`.
#[derive(Clone)]
struct Event {
    row: CalendarEventRow,
    from: NaiveDate,
    days: u64,
    start: Option<i32>,
}

fn event(id: i32, title: &str, day: u32, days: u64, start: Option<i32>) -> Event {
    Event {
        row: CalendarEventRow {
            id,
            title: title.into(),
            deletable: true,
            editable: true,
            calendar: "Work".into(),
            date_label: format!("December {day}").into(),
            detail: start
                .map_or("All day".into(), |start| format!("{}:00", start / 60))
                .into(),
            color: slint::Color::from_rgb_u8(0x42, 0x85, 0xf4),
            ..Default::default()
        },
        from: december(day),
        days,
        start,
    }
}

/// Two dates of one series on Monday, which also has the first of two days of
/// a fair. Tuesday has only the second, and Wednesday ends with an event that
/// can't be deleted.
fn events() -> Vec<Event> {
    let mut events = vec![
        event(1, "Fair", 14, 2, None),
        event(2, "Stand-up", 14, 1, Some(9 * 60)),
        event(2, "Wrap-up", 14, 1, Some(15 * 60)),
        event(3, "Review", 16, 1, Some(14 * 60)),
        event(4, "Dinner", 16, 1, Some(20 * 60)),
        event(5, "Travel", 21, 1, Some(8 * 60)),
    ];
    events[1].row.recurrence_id = "1000".into();
    events[2].row.recurrence_id = "2000".into();
    events[4].row.deletable = false;
    events
}

/// One that its organizer cancelled, which goes without a question.
fn cancelled(id: i32, title: &str, day: u32, start: i32) -> Event {
    let mut event = event(id, title, day, 1, Some(start));
    event.row.deletable = false;
    event.row.removable = true;
    event.row.status = "CANCELLED".into();
    event
}

/// What the app would load for the selected day.
fn load(ui: &GridHarness, events: &[Event], selected: NaiveDate) {
    let on = |date: NaiveDate| -> Vec<CalendarEventRow> {
        events
            .iter()
            .filter(|event| (event.from..event.from + Days::new(event.days)).contains(&date))
            .map(|event| event.row.clone())
            .collect()
    };
    let (first, shown) = if ui.get_view_mode() == "day" {
        (selected, 1)
    } else {
        let into = selected.weekday().num_days_from_monday();
        (selected - Days::new(into.into()), 7)
    };
    let column = |date: NaiveDate| (date - first).num_days();
    let mut bars: Vec<CalendarBar> = Vec::new();
    for event in events.iter().filter(|event| event.start.is_none()) {
        let from = column(event.from).max(0);
        let until = (column(event.from) + event.days as i64).min(shown);
        if from < until {
            bars.push(CalendarBar {
                event: event.row.clone(),
                column: from as i32,
                span: (until - from) as i32,
                lane: bars.len() as i32,
                ..Default::default()
            });
        }
    }
    let blocks: Vec<_> = events
        .iter()
        .filter(|event| (0..shown).contains(&column(event.from)))
        .filter_map(|event| {
            Some(CalendarTimedBlock {
                event: event.row.clone(),
                column: column(event.from) as i32,
                start_minutes: event.start?,
                end_minutes: event.start? + 60,
                lanes: 1,
                lane_span: 1,
                ..Default::default()
            })
        })
        .collect();
    let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let week: Vec<_> = (0..shown)
        .map(|index| {
            let date = first + Days::new(index as u64);
            let here =
                |bar: &&CalendarBar| (bar.column..bar.column + bar.span).contains(&(index as i32));
            let from = |lane: i32| {
                let bars = bars.iter().filter(here);
                bars.filter(|bar| bar.lane >= lane).count() as i32
            };
            CalendarWeekDay {
                weekday: names[date.weekday().num_days_from_monday() as usize].into(),
                day: date.day().to_string().into(),
                iso_date: date.to_string().into(),
                date_label: date.format("%B %-d").to_string().into(),
                more_from: ModelRc::from([from(0), from(1), from(2), from(3)]),
                events: ModelRc::from(&*on(date)),
                ..Default::default()
            }
        })
        .collect();
    let month = selected.with_day(1).unwrap();
    let start = month - Days::new(month.weekday().num_days_from_monday().into());
    // Each event in the first lane that is free in its week.
    let mut month_bars: Vec<CalendarBar> = Vec::new();
    for event in events {
        let from = (event.from - start).num_days();
        for row in from / 7..=(from + event.days as i64 - 1) / 7 {
            let first = (from - row * 7).max(0) as i32;
            let until = (from + event.days as i64 - row * 7).min(7) as i32;
            let free = |lane: &i32| {
                !month_bars.iter().any(|bar| {
                    (bar.row, bar.lane) == (row as i32, *lane)
                        && bar.column < until
                        && bar.column + bar.span > first
                })
            };
            let lane = (0..).find(free).unwrap();
            month_bars.push(CalendarBar {
                event: event.row.clone(),
                row: row as i32,
                column: first,
                span: until - first,
                lane,
                continues_before: from < row * 7,
                continues_after: from + event.days as i64 > row * 7 + 7,
                time_label: event
                    .start
                    .map_or_else(Default::default, |at| format!("{}:00", at / 60).into()),
            });
        }
    }
    month_bars.retain(|bar| (0..6).contains(&bar.row));
    let lanes: Vec<_> = (0..6)
        .map(|row| {
            let bars = month_bars.iter().filter(|bar| bar.row == row);
            bars.map(|bar| bar.lane + 1).max().unwrap_or(0)
        })
        .collect();
    let more_from = |index: i32, lane: i32| {
        let here = month_bars.iter().filter(|bar| {
            bar.row == index / 7 && (bar.column..bar.column + bar.span).contains(&(index % 7))
        });
        here.filter(|bar| bar.lane >= lane).count() as i32
    };
    let month: Vec<_> = (0..42)
        .map(|index| {
            let date = start + Days::new(index);
            CalendarDay {
                day: date.day().to_string().into(),
                iso_date: date.to_string().into(),
                date_label: date.format("%B %-d").to_string().into(),
                is_selected: date == selected,
                outside_month: date.month() != selected.month(),
                more_from: ModelRc::from([0, 1, 2, 3, 4].map(|lane| more_from(index as i32, lane))),
                has_events: !on(date).is_empty(),
                events: ModelRc::from(&*on(date)),
                ..Default::default()
            }
        })
        .collect();
    ui.set_lanes(bars.len() as i32);
    ui.set_bars(ModelRc::from(&*bars));
    ui.set_blocks(ModelRc::from(&*blocks));
    ui.set_week(ModelRc::from(&*week));
    ui.set_month(ModelRc::from(&*month));
    ui.set_month_bars(ModelRc::from(&*month_bars));
    ui.set_month_lanes(ModelRc::from(&*lanes));
    ui.set_day_events(ModelRc::from(&*on(selected)));
    ui.set_selected(selected.to_string().into());
}

struct Page {
    ui: GridHarness,
    window: Rc<MinimalSoftwareWindow>,
    events: Rc<RefCell<Vec<Event>>>,
    asked: Rc<RefCell<Vec<String>>>,
}

impl Page {
    /// The view with Monday 14 December selected, and the keyboard nowhere.
    fn new(mode: &str, compact: bool) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = GridHarness::new().unwrap();
        ui.global::<MotionSettings>().set_enabled(false);
        let keys = ui.global::<CalendarKeys>();
        keys.on_target(calendar_grid_keys::target);
        keys.on_month_place(calendar_grid_keys::month_place);
        keys.on_list_place(calendar_grid_keys::list_place);
        ui.global::<DateTimeFields>()
            .on_step_date(|date, step, first_weekday| {
                use date_fields::DateStep as To;
                let step = match step {
                    DateStep::PreviousDay => To::PreviousDay,
                    DateStep::NextDay => To::NextDay,
                    DateStep::PreviousWeek => To::PreviousWeek,
                    DateStep::NextWeek => To::NextWeek,
                    DateStep::WeekStart => To::WeekStart,
                    DateStep::WeekEnd => To::WeekEnd,
                    DateStep::PreviousMonth => To::PreviousMonth,
                    DateStep::NextMonth => To::NextMonth,
                    DateStep::PreviousYear => To::PreviousYear,
                    DateStep::NextYear => To::NextYear,
                };
                assert_eq!(first_weekday, 0);
                let date = date_fields::parse_iso(&date).unwrap();
                date_fields::iso(date_fields::step_date(date, step, chrono::Weekday::Mon)).into()
            });
        ui.set_view_mode(mode.into());
        ui.set_compact(compact);
        let events = Rc::new(RefCell::new(events()));
        let asked = Rc::new(RefCell::new(Vec::new()));
        let (heard, all, weak) = (asked.clone(), events.clone(), ui.as_weak());
        ui.on_asked(move |what| {
            heard.borrow_mut().push(what.trim_end().to_owned());
            if let Some(date) = what.strip_prefix("select ") {
                load(&weak.unwrap(), &all.borrow(), date.parse().unwrap());
            }
        });
        load(&ui, &events.borrow(), december(14));
        let size = if compact { (400, 800) } else { (900, 720) };
        ui.window()
            .set_size(slint::PhysicalSize::new(size.0, size.1));
        ui.show().unwrap();
        let page = Self {
            ui,
            window,
            events,
            asked,
        };
        page.wait(20);
        page.draw(None);
        page
    }

    /// The same with the keyboard brought there by Tab.
    fn by_tab(mode: &str, compact: bool) -> Self {
        let page = Self::new(mode, compact);
        page.tab_in();
        page
    }

    fn tab_in(&self) {
        for _ in 0..20 {
            self.key(Key::Tab);
            if self.place().is_some() {
                return;
            }
        }
        panic!("Tab never comes to the days");
    }

    fn draw(&self, name: Option<&str>) -> Vec<Rgb8Pixel> {
        let size = self.window.size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        if let Some(name) = name
            && let Some(folder) = std::env::var_os("FLECTAR_CALENDAR_KEYS_SCREENSHOT_DIR")
        {
            let folder = std::path::PathBuf::from(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let bytes: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            let file = folder.join(format!("{name}.png"));
            let color = image::ColorType::Rgb8;
            image::save_buffer(file, &bytes, size.width, size.height, color).unwrap();
        }
        pixels
    }

    /// Both themes.
    fn draw_both(&self, name: &str) {
        self.draw(Some(name));
        self.ui.set_dark(true);
        self.wait(20);
        self.draw(Some(&format!("{name}-dark")));
        self.ui.set_dark(false);
        self.wait(20);
    }

    fn wait(&self, milliseconds: u64) {
        for _ in 0..milliseconds.div_ceil(10) {
            CLOCK.set(CLOCK.get() + Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
        }
    }

    fn key(&self, key: Key) {
        self.held(key, 0);
    }

    /// Hold the key for so many repeats, 30 ms apart.
    fn held(&self, key: Key, repeats: usize) {
        let text = SharedString::from(key);
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        for _ in 0..repeats {
            self.wait(30);
            window.dispatch_event(WindowEvent::KeyPressRepeated { text: text.clone() });
        }
        self.wait(20);
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.draw(None);
    }

    fn with_shift(&self, key: Key) {
        let shift = SharedString::from(Key::Shift);
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed {
            text: shift.clone(),
        });
        self.key(key);
        window.dispatch_event(WindowEvent::KeyReleased { text: shift });
    }

    /// The day or event a screen reader is told the keyboard is on. None while
    /// the keyboard isn't among them.
    fn place(&self) -> Option<ItemRc> {
        let inner = WindowInner::from_pub(self.ui.window());
        let mut item = inner.focus_item.borrow().upgrade()?;
        let place = loop {
            // The bar with the views tells its place as well.
            if item.accessible_role() == AccessibleRole::List
                && let Some(place) = text(&item, Property::DelegateFocus)
            {
                break place;
            }
            item = item.parent_item(ParentItemTraversalMode::StopAtPopups)?;
        };
        let mut found = Vec::new();
        item.visit_descendants(|item| {
            if text(item, Property::ItemIndex).as_ref() == Some(&place) && item.is_visible() {
                found.push(item.clone());
            }
            ControlFlow::<()>::Continue(())
        });
        assert!(found.len() <= 1, "{place} is there {} times", found.len());
        found.pop()
    }

    /// What that is called.
    fn at(&self) -> String {
        let place = self.place().expect("the keyboard is among the days");
        let label = text(&place, Property::Label).unwrap();
        label.trim_start_matches("View details for ").to_owned()
    }

    fn find(&self, role: AccessibleRole, name: &str) -> Option<ItemRc> {
        let inner = WindowInner::from_pub(self.ui.window());
        let root = inner
            .active_popups()
            .last()
            .map_or_else(|| inner.component(), |popup| popup.component.clone());
        ItemRc::new_root(root).visit_descendants(|item| {
            let label = text(item, Property::Label);
            let here = item.accessible_role() == role && item.is_visible();
            if here && label.is_some_and(|label| label.starts_with(name)) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    }

    fn details_of(&self) -> bool {
        self.find(AccessibleRole::Groupbox, "Event details")
            .is_some()
    }

    fn popups(&self) -> usize {
        WindowInner::from_pub(self.ui.window())
            .active_popups()
            .len()
    }

    /// Where a button starts and ends, from the top of the window.
    fn sides(&self, name: &str) -> (f32, f32) {
        let item = self.find(AccessibleRole::Button, name).unwrap();
        let top = item.map_to_window(item.geometry().origin).y;
        (top, top + item.geometry().height())
    }

    fn middle(&self, name: &str) -> LogicalPosition {
        let item = self.find(AccessibleRole::Button, name).unwrap();
        let LogicalPoint { x, y, .. } = item.map_to_window(item.geometry().center());
        LogicalPosition::new(x, y)
    }

    fn click(&self, name: &str) {
        self.press(self.middle(name), PointerEventButton::Left);
        self.release(self.middle(name), PointerEventButton::Left);
    }

    fn press(&self, position: LogicalPosition, button: PointerEventButton) {
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        self.wait(20);
    }

    fn release(&self, position: LogicalPosition, button: PointerEventButton) {
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        window.dispatch_event(WindowEvent::PointerExited);
        self.wait(20);
    }

    /// An event is gone as soon as the calendar asks for it.
    fn goes_at_once(&self) {
        let (heard, all, weak) = (self.asked.clone(), self.events.clone(), self.ui.as_weak());
        self.ui.on_asked(move |what| {
            heard.borrow_mut().push(what.trim_end().to_owned());
            if let Some(id) = what.trim_end().strip_prefix("delete ") {
                all.borrow_mut()
                    .retain(|event| event.row.id.to_string() != id);
                let ui = weak.unwrap();
                let selected = ui.get_selected().parse().unwrap();
                load(&ui, &all.borrow(), selected);
            }
        });
    }

    /// The app selects a day on its own, with what it just saved.
    fn selects(&self, day: u32, saved: i32, date: &str) {
        let keys = self.ui.global::<CalendarKeys>();
        load(&self.ui, &self.events.borrow(), december(day));
        keys.set_saved_date(date.into());
        keys.set_saved(saved);
        self.wait(20);
        self.draw(None);
    }

    /// How many things a screen reader is told the list with this name has.
    fn count(&self, name: &str) -> Option<usize> {
        let list = self.find(AccessibleRole::List, name).unwrap();
        text(&list, Property::ItemCount)?.parse().ok()
    }

    fn take_asked(&self) -> Vec<String> {
        self.asked.take()
    }

    /// A sync lists the events anew.
    fn sync(&self) {
        let selected = self.ui.get_selected().parse().unwrap();
        load(&self.ui, &self.events.borrow(), selected);
        self.wait(20);
        self.draw(None);
    }
}

fn text(item: &ItemRc, what: Property) -> Option<String> {
    let text = item.accessible_string_property(what)?;
    (!text.is_empty()).then(|| text.into())
}

/// Tab enters once, on the first event of the day, and the next Tab leaves.
#[test]
fn up_and_down_go_through_the_events_of_a_day() {
    let page = Page::by_tab("week", false);
    assert_eq!(page.at(), "Fair");
    assert_eq!(page.count("Dec 14"), None);
    page.draw_both("week-all-day");
    let in_view = page.sides("View details for Stand-up");
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Stand-up");
    // The hours scroll only as far as an event needs.
    assert_eq!(page.sides("View details for Stand-up"), in_view);
    page.draw_both("week-event");
    let hears = text(&page.place().unwrap(), Property::Description);
    assert_eq!(hears.as_deref(), Some("Work · December 14 · 9:00"));
    for _ in 0..2 {
        page.key(Key::DownArrow);
        assert_eq!(page.at(), "Wrap-up");
        let (top, bottom) = page.sides("View details for Wrap-up");
        assert!(top > in_view.0 && bottom <= 720.0, "{top} to {bottom}");
    }
    for name in ["Stand-up", "Fair", "December 14", "December 14"] {
        page.key(Key::UpArrow);
        assert_eq!(page.at(), name);
    }
    page.draw_both("week-day");
    let hears = text(&page.place().unwrap(), Property::Description);
    assert_eq!(hears.as_deref(), Some("3 events"));
    // Nothing there to open.
    page.key(Key::Return);
    assert!(!page.details_of());
    assert!(page.take_asked().is_empty());
    page.key(Key::Tab);
    assert!(page.place().is_none());
}

/// The time stays across a day without one, and the hours follow.
#[test]
fn left_and_right_go_to_the_event_at_the_same_time() {
    let page = Page::by_tab("week", false);
    page.key(Key::End);
    assert_eq!(page.at(), "December 20");
    page.key(Key::Home);
    page.key(Key::DownArrow);
    page.key(Key::DownArrow);
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Wrap-up");
    page.key(Key::RightArrow);
    assert_eq!(page.at(), "December 15");
    page.key(Key::RightArrow);
    assert_eq!(page.at(), "Review");
    assert_eq!(
        page.take_asked(),
        [
            "select 2026-12-20",
            "select 2026-12-14",
            "select 2026-12-15",
            "select 2026-12-16"
        ]
    );
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Dinner");
    let dinner = page.place().unwrap();
    let place = dinner.map_to_window(dinner.geometry().origin);
    assert!(place.y > 200. && place.y + 30. < 720., "{place:?}");
    page.draw_both("week-evening");
    // A week on, to the same day, and back.
    page.key(Key::PageDown);
    assert_eq!(page.at(), "December 23");
    page.key(Key::PageUp);
    assert_eq!(page.at(), "Dinner");
}

/// A key that is held over the edge of the week loads the first day and the
/// one where it ends.
#[test]
fn a_held_arrow_loads_only_where_it_ends() {
    let page = Page::by_tab("week", false);
    page.key(Key::UpArrow);
    page.held(Key::RightArrow, 12);
    assert_eq!(page.take_asked(), ["select 2026-12-15"]);
    page.wait(200);
    assert_eq!(page.take_asked(), ["select 2026-12-27"]);
    assert_eq!(page.at(), "December 27");
    // Another key, and leaving, don't wait for it.
    page.held(Key::LeftArrow, 5);
    page.take_asked();
    page.key(Key::Return);
    assert_eq!(page.take_asked(), ["select 2026-12-21"]);
    page.held(Key::LeftArrow, 2);
    page.take_asked();
    page.key(Key::Tab);
    assert_eq!(page.take_asked(), ["select 2026-12-18"]);
}

#[test]
fn a_held_arrow_in_the_month_loads_only_where_it_ends() {
    let page = Page::by_tab("month", false);
    page.held(Key::DownArrow, 9);
    page.wait(200);
    assert_eq!(
        page.take_asked(),
        ["select 2026-12-21", "select 2027-02-22"]
    );
    assert_eq!(page.at(), "February 22");
}

#[test]
fn return_opens_an_event_and_the_keyboard_comes_back_to_it() {
    let page = Page::by_tab("day", false);
    page.key(Key::DownArrow);
    for key in [Key::Return, Key::Space] {
        page.key(key);
        assert!(page.details_of());
        page.key(Key::Escape);
        assert!(!page.details_of());
        assert_eq!(page.at(), "Stand-up");
    }
    for key in [Key::Menu, Key::F10] {
        if key == Key::F10 {
            page.with_shift(key);
        } else {
            page.key(key);
        }
        assert_eq!(page.popups(), 1);
        page.draw_both("day-menu");
        page.key(Key::Escape);
        assert_eq!(page.popups(), 0);
        assert_eq!(page.at(), "Stand-up");
    }
    // A day on and back.
    page.key(Key::PageDown);
    assert_eq!(page.at(), "December 15");
    page.key(Key::LeftArrow);
    assert_eq!(page.at(), "Stand-up");
    assert_eq!(
        page.take_asked(),
        ["select 2026-12-15", "select 2026-12-14"]
    );
}

/// Delete asks as the menu does. What takes the place of the event has the
/// keyboard then, and the day once none is left.
#[test]
fn delete_asks_and_goes_on_from_there() {
    let page = Page::by_tab("week", false);
    let delete = |gone: usize, asked: &str| {
        page.key(Key::Delete);
        let question = page.find(AccessibleRole::Button, "Delete").unwrap();
        question.accessible_action(&AccessibilityAction::Default);
        page.wait(20);
        assert_eq!(page.take_asked(), [asked]);
        page.events.borrow_mut().remove(gone);
        page.sync();
        page.at()
    };
    page.key(Key::DownArrow);
    assert_eq!(delete(1, "delete 2"), "Wrap-up");
    assert_eq!(delete(1, "delete 2"), "Fair");
    assert_eq!(delete(0, "delete 1"), "December 14");
    // No question for a day, nor for an event whose menu doesn't offer it.
    page.key(Key::Delete);
    page.key(Key::RightArrow);
    page.key(Key::RightArrow);
    page.key(Key::DownArrow);
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Dinner");
    page.take_asked();
    page.key(Key::Delete);
    assert!(page.take_asked().is_empty());
    assert!(page.find(AccessibleRole::Button, "Delete").is_none());
    assert_eq!(page.at(), "Dinner");
}

/// A sync that lists the events anew, one of them for the first time, leaves
/// the keyboard on the date of the series where it was.
#[test]
fn a_sync_leaves_the_keyboard_where_it_was() {
    let page = Page::by_tab("week", false);
    page.key(Key::DownArrow);
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Wrap-up");
    let early = event(9, "Breakfast", 14, 1, Some(7 * 60));
    page.events.borrow_mut().insert(0, early);
    page.sync();
    assert_eq!(page.at(), "Wrap-up");
    page.key(Key::UpArrow);
    assert_eq!(page.at(), "Stand-up");
    page.key(Key::UpArrow);
    assert_eq!(page.at(), "Breakfast");
}

/// Four all-day events show two and "+2 more", which opens the day's list.
#[test]
fn more_events_than_fit_open_in_their_list() {
    let page = Page::new("week", false);
    for id in 11..14 {
        let more = event(id, &format!("Trip {id}"), 14, 1, None);
        page.events.borrow_mut().push(more);
    }
    page.sync();
    page.tab_in();
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Trip 11");
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Show all events on December 14");
    page.draw_both("week-more");
    page.key(Key::Return);
    assert_eq!(page.at(), "Fair");
    page.key(Key::Escape);
    assert_eq!(page.at(), "Show all events on December 14");
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Stand-up");
}

#[test]
fn the_month_goes_by_days_and_weeks() {
    let page = Page::by_tab("month", false);
    assert_eq!(page.at(), "December 14");
    assert_eq!(page.count("December 2026"), Some(42));
    page.draw_both("month-day");
    for more in [
        event(41, "Product workshop", 14, 1, Some(11 * 60)),
        event(42, "Dentist", 14, 1, Some(17 * 60)),
        event(43, "Planning", 1, 1, Some(10 * 60)),
        event(44, "Holiday", 7, 2, None),
        event(45, "Concert", 18, 1, Some(20 * 60)),
        event(46, "Trip to the coast", 24, 5, None),
    ] {
        page.events.borrow_mut().push(more);
    }
    page.sync();
    page.draw_both("month-events");
    for (key, there) in [
        (Key::RightArrow, "December 15"),
        (Key::DownArrow, "December 22"),
        (Key::Home, "December 21"),
        (Key::End, "December 27"),
        (Key::UpArrow, "December 20"),
        (Key::LeftArrow, "December 19"),
        (Key::PageDown, "January 19"),
        (Key::PageUp, "December 19"),
    ] {
        page.key(key);
        assert_eq!(page.at(), there);
    }
    page.take_asked();
    page.with_shift(Key::PageDown);
    page.with_shift(Key::PageUp);
    assert_eq!(
        page.take_asked(),
        ["select 2027-12-19", "select 2026-12-19"]
    );
    // A day without events has no list.
    page.key(Key::Return);
    assert_eq!(page.popups(), 0);
}

#[test]
fn return_in_the_month_opens_the_events_of_the_day() {
    let page = Page::by_tab("month", false);
    page.key(Key::Return);
    assert_eq!((page.popups(), page.at()), (1, "Fair".into()));
    page.key(Key::End);
    assert_eq!(page.at(), "Wrap-up");
    page.key(Key::UpArrow);
    assert_eq!(page.at(), "Stand-up");
    page.draw_both("month-list");
    page.key(Key::Menu);
    assert_eq!(page.popups(), 2);
    page.draw_both("month-list-menu");
    page.key(Key::Escape);
    assert_eq!((page.popups(), page.at()), (1, "Stand-up".into()));
    page.key(Key::Return);
    assert!(page.details_of());
    page.key(Key::Escape);
    assert_eq!((page.popups(), page.at()), (0, "December 14".into()));
    page.key(Key::Return);
    page.key(Key::Delete);
    assert_eq!(page.popups(), 0);
    assert!(page.find(AccessibleRole::Button, "Delete").is_some());
    page.key(Key::Escape);
    page.key(Key::Return);
    page.key(Key::Escape);
    assert_eq!((page.popups(), page.at()), (0, "December 14".into()));
}

/// The arrows go on from what the mouse chose. Its click shows no ring.
#[test]
fn the_mouse_takes_the_keyboard_along() {
    let page = Page::new("week", false);
    page.click("View details for Review");
    assert!(page.details_of());
    page.key(Key::Escape);
    assert_eq!(page.at(), "Review");
    let without = page.draw(None);
    page.key(Key::DownArrow);
    page.key(Key::UpArrow);
    assert_eq!(page.at(), "Review");
    assert!(page.draw(None) != without, "the ring shows");
    page.click("December 17");
    assert_eq!(page.at(), "December 17");
    // The day of the event was selected as well.
    assert_eq!(
        page.take_asked(),
        ["select 2026-12-16", "select 2026-12-17"]
    );
}

/// On a phone the month and the events below it are a stop each.
#[test]
fn a_phone_has_the_days_events_below_the_month() {
    let page = Page::by_tab("month", true);
    assert_eq!(page.at(), "December 14");
    page.draw_both("phone-month");
    page.key(Key::Return);
    assert_eq!(page.at(), "Fair");
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Stand-up");
    page.draw_both("phone-event");
    page.key(Key::Return);
    assert!(page.details_of());
    page.key(Key::Escape);
    assert_eq!(page.at(), "Stand-up");
    page.key(Key::Escape);
    assert_eq!(page.at(), "December 14");
    page.key(Key::Tab);
    assert_eq!(page.at(), "Stand-up");
    page.key(Key::Tab);
    assert!(page.place().is_none());
}

/// Delete takes out one cancelled event, however long it is held. The next
/// one waits for a press of its own, and so does the question for the user's.
fn hold_delete(mode: &str, compact: bool) {
    let page = Page::new(mode, compact);
    *page.events.borrow_mut() = vec![
        cancelled(21, "Call", 14, 9 * 60),
        cancelled(22, "Lunch", 14, 12 * 60),
        event(23, "Review", 14, 1, Some(15 * 60)),
    ];
    page.goes_at_once();
    page.sync();
    page.tab_in();
    if compact {
        page.key(Key::Return);
    }
    let question = || page.find(AccessibleRole::Button, "Delete").is_some();
    assert_eq!(page.at(), "Call");
    page.held(Key::Delete, 8);
    assert_eq!(page.take_asked(), ["delete 21"]);
    assert_eq!(page.at(), "Lunch");
    page.held(Key::Delete, 8);
    assert_eq!(page.take_asked(), ["delete 22"]);
    assert_eq!(page.at(), "Review");
    assert!(!question());
    page.key(Key::Delete);
    assert!(question());
}

#[test]
fn a_held_delete_takes_out_one_event() {
    hold_delete("week", false);
}

#[test]
fn a_held_delete_takes_out_one_event_on_a_phone() {
    hold_delete("month", true);
}

#[test]
fn a_held_return_opens_the_list_and_no_event() {
    let page = Page::by_tab("month", false);
    for key in [Key::Return, Key::Space] {
        page.held(key, 8);
        assert_eq!((page.popups(), page.at()), (1, "Fair".into()));
        assert!(!page.details_of());
        page.key(Key::Menu);
        page.key(Key::Escape);
        page.held(Key::Menu, 8);
        assert_eq!(page.popups(), 2);
        page.key(Key::Escape);
        page.key(Key::Escape);
        assert_eq!((page.popups(), page.at()), (0, "December 14".into()));
    }
}

#[test]
fn a_held_return_on_a_phone_goes_to_the_events_and_opens_none() {
    let page = Page::by_tab("month", true);
    page.held(Key::Return, 8);
    assert_eq!(page.at(), "Fair");
    assert!(!page.details_of());
}

/// Delete does nothing for an event that can't be deleted, so its list stays.
#[test]
fn a_days_list_stays_for_an_event_that_cannot_go() {
    let page = Page::by_tab("month", false);
    page.key(Key::RightArrow);
    page.key(Key::RightArrow);
    page.key(Key::Return);
    page.key(Key::End);
    assert_eq!(page.at(), "Dinner");
    page.key(Key::Delete);
    assert_eq!((page.popups(), page.at()), (1, "Dinner".into()));
}

/// The hours start at the morning again after the month.
#[test]
fn tab_brings_the_event_with_the_keyboard_into_view() {
    let page = Page::by_tab("week", false);
    page.key(Key::RightArrow);
    page.key(Key::RightArrow);
    page.key(Key::DownArrow);
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Dinner");
    page.key(Key::Tab);
    for mode in ["month", "week"] {
        page.ui.set_view_mode(mode.into());
        page.wait(20);
        page.draw(None);
    }
    let dinner = "View details for Dinner";
    assert!(page.find(AccessibleRole::Button, dinner).is_none());
    page.tab_in();
    assert_eq!(page.at(), "Dinner");
    let (top, bottom) = page.sides(dinner);
    assert!(top > 200.0 && bottom <= 720.0, "{top} to {bottom}");
}

/// New event starts on the day of the event that was clicked. Its menu stays
/// open, as the day waits for it, and a drag from an event does nothing.
#[test]
fn a_click_on_an_event_selects_its_day() {
    let page = Page::new("week", false);
    let review = page.middle("View details for Review");
    let below = LogicalPosition::new(review.x, review.y + 120.0);
    page.press(review, PointerEventButton::Left);
    page.release(below, PointerEventButton::Left);
    assert!(!page.details_of());
    assert!(page.take_asked().is_empty());
    // The details open at once.
    page.press(review, PointerEventButton::Left);
    page.release(review, PointerEventButton::Left);
    assert!(page.details_of());
    assert_eq!(page.take_asked(), ["select 2026-12-16"]);
    page.key(Key::Escape);
    assert_eq!(page.at(), "Review");

    let fair = LogicalPosition::new(
        page.middle("December 14").x,
        page.middle("View details for Fair").y,
    );
    page.press(fair, PointerEventButton::Right);
    page.release(fair, PointerEventButton::Right);
    assert_eq!(page.popups(), 1);
    assert!(page.take_asked().is_empty());
    page.key(Key::Escape);
    assert_eq!((page.popups(), page.at()), (0, "Fair".into()));
    assert_eq!(page.take_asked(), ["select 2026-12-14"]);
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Stand-up");
}

/// A save, Today and the small month select a day, and the keyboard goes along.
#[test]
fn the_keyboard_follows_the_selected_day() {
    let page = Page::by_tab("week", false);
    page.key(Key::DownArrow);
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Wrap-up");
    // It is moved to Wednesday.
    page.events.borrow_mut()[2].from = december(16);
    page.selects(16, 2, "2000");
    assert_eq!(page.at(), "Wrap-up");
    page.key(Key::UpArrow);
    assert_eq!(page.at(), "Review");
    // A new one, and one in a calendar that doesn't show.
    let lunch = event(31, "Lunch", 17, 1, Some(12 * 60));
    page.events.borrow_mut().push(lunch);
    page.selects(17, 31, "");
    assert_eq!(page.at(), "Lunch");
    page.selects(18, 99, "");
    assert_eq!(page.at(), "December 18");
    page.selects(14, 0, "");
    assert_eq!(page.at(), "December 14");
    // Tab comes to the first event of the day that was selected meanwhile.
    page.key(Key::Tab);
    page.selects(16, 0, "");
    page.tab_in();
    assert_eq!(page.at(), "Review");
    assert!(page.take_asked().is_empty());
}

#[test]
fn the_keyboard_follows_the_selected_day_in_the_month() {
    let page = Page::by_tab("month", false);
    page.selects(21, 5, "");
    assert_eq!(page.at(), "December 21");
    page.key(Key::RightArrow);
    assert_eq!(page.take_asked(), ["select 2026-12-22"]);
}

/// Down right after a held arrow goes on from the day where that ended.
#[test]
fn a_key_after_a_held_arrow_is_not_lost() {
    let page = Page::by_tab("week", false);
    page.key(Key::UpArrow);
    page.held(Key::RightArrow, 6);
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Travel");
}

/// The events below a phone's month start with the day's first. Once the last
/// one has gone, the keyboard is on the day.
#[test]
fn a_phones_list_starts_with_its_first_event() {
    let page = Page::by_tab("month", true);
    page.key(Key::Return);
    page.key(Key::DownArrow);
    page.key(Key::DownArrow);
    assert_eq!(page.at(), "Wrap-up");
    page.key(Key::Escape);
    page.key(Key::RightArrow);
    page.key(Key::RightArrow);
    page.key(Key::Tab);
    assert_eq!(page.at(), "Review");
    page.key(Key::Escape);
    *page.events.borrow_mut() = vec![cancelled(21, "Call", 16, 9 * 60)];
    page.goes_at_once();
    page.sync();
    page.key(Key::Tab);
    assert_eq!(page.at(), "Call");
    page.take_asked();
    page.key(Key::Delete);
    page.wait(20);
    assert_eq!(page.take_asked(), ["delete 21"]);
    assert_eq!(page.at(), "December 16");
}

/// Escape brings the keyboard back to a day that was tapped, in sight.
#[test]
fn escape_shows_where_the_keyboard_went_on_a_phone() {
    let page = Page::new("month", true);
    page.click("December 14");
    let tapped = page.draw(None);
    page.key(Key::Tab);
    assert_eq!(page.at(), "Fair");
    page.key(Key::Escape);
    assert_eq!(page.at(), "December 14");
    assert!(page.draw(None) != tapped, "the ring shows");
}

/// The hours end at midnight.
#[test]
fn the_hours_scroll_no_further_than_midnight() {
    let page = Page::new("week", false);
    let late = event(41, "Night train", 14, 1, Some(23 * 60));
    page.events.borrow_mut().push(late);
    page.sync();
    page.tab_in();
    for _ in 0..3 {
        page.key(Key::DownArrow);
    }
    assert_eq!(page.at(), "Night train");
    let (_, bottom) = page.sides("View details for Night train");
    assert!((bottom - 720.0).abs() < 1.0, "{bottom}");
}

/// The day under the pointer is the one selected, so the month stays.
#[test]
fn a_click_on_a_long_event_selects_the_day_under_it() {
    let page = Page::new("month", false);
    let mut visit = event(51, "Visit", 1, 5, None);
    visit.row.detail = "Until Friday".into();
    visit.from = december(1) - Days::new(1);
    page.events.borrow_mut().push(visit);
    page.sync();
    let friday = page.middle("December 4");
    let name = "View details for Visit";
    let at = LogicalPosition::new(friday.x, page.middle(name).y);
    page.press(at, PointerEventButton::Left);
    page.release(at, PointerEventButton::Left);
    assert!(page.details_of());
    assert_eq!(page.take_asked(), ["select 2026-12-04"]);
    page.key(Key::Escape);
    assert_eq!(page.at(), "December 4");
    // Its menu on Thursday.
    let thursday = LogicalPosition::new(page.middle("December 3").x, at.y);
    page.press(thursday, PointerEventButton::Right);
    page.release(thursday, PointerEventButton::Right);
    page.key(Key::Escape);
    assert_eq!(page.take_asked(), ["select 2026-12-03"]);
    // In the week, and with a screen reader, which has no pointer.
    page.ui.set_view_mode("week".into());
    page.sync();
    let wednesday = page.middle("December 2").x;
    let at = LogicalPosition::new(wednesday, page.middle(name).y);
    page.press(at, PointerEventButton::Left);
    page.release(at, PointerEventButton::Left);
    assert_eq!(page.take_asked(), ["select 2026-12-02"]);
    page.key(Key::Escape);
    assert_eq!(page.at(), "Visit");
    let visit = page.find(AccessibleRole::Button, name).unwrap();
    visit.accessible_action(&AccessibilityAction::Default);
    page.wait(20);
    assert!(page.details_of());
    assert_eq!(page.take_asked(), ["select 2026-11-30"]);
}

/// One date of a daily series moves to a day that has its own, which comes
/// first there. Once the whole series moves, its dates have other names.
#[test]
fn the_keyboard_follows_one_date_of_a_series() {
    let page = Page::new("week", false);
    let daily = |day: u32| {
        let mut date = event(61, "Daily", day, 1, Some(9 * 60));
        date.row.recurrence_id = format!("{day}").into();
        date
    };
    let mut dates: Vec<_> = (14..18).map(daily).collect();
    dates[0].from = december(16);
    dates[0].start = Some(14 * 60);
    dates[0].row.title = "Daily, moved".into();
    *page.events.borrow_mut() = vec![event(1, "Fair", 14, 2, None)];
    page.sync();
    page.tab_in();
    *page.events.borrow_mut() = dates;
    page.selects(16, 61, "14");
    assert_eq!(page.at(), "Daily, moved");
    page.selects(17, 61, "99");
    assert_eq!(page.at(), "Daily");
}
