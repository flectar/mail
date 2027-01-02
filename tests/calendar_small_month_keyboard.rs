//! The small month in the calendar's sidebar from the keyboard (#2255).
use chrono::{Datelike, Days, Months, NaiveDate, Weekday};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, SharedString, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

#[path = "../src/date_fields.rs"]
#[allow(dead_code, reason = "the small month only steps through dates")]
mod date_fields;
#[path = "../src/date_fields_ui.rs"]
#[allow(dead_code, reason = "the small month only steps through dates")]
mod date_fields_ui;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    import { CalendarDay } from "../ui/models.slint";
    import { FunctionalCalendarView } from "../ui/components/calendar.slint";
    import { AppTheme, MotionSettings } from "../ui/design-system.slint";
    export { DateGridDay, DateStep, DateTimeFields } from "../ui/components/date-time-fields.slint";

    export component Sidebar inherits Window {
        in property <[CalendarDay]> days;
        in property <string> selected-date;
        in property <string> month-title;
        in property <bool> dark;
        callback navigate(string, int);
        callback select-date(string);
        init => {
            MotionSettings.enabled = false;
            Palette.color-scheme = ColorScheme.light;
        }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        background: AppTheme.surface;

        FunctionalCalendarView {
            width: parent.width;
            height: parent.height;
            view-mode: "week";
            month-title: root.month-title;
            month-days: root.days;
            selected-date: root.selected-date;
            title-color: AppTheme.heading;
            body-color: AppTheme.body;
            secondary-color: AppTheme.secondary;
            muted-color: AppTheme.muted;
            accent-color: AppTheme.accent;
            surface-color: AppTheme.surface;
            background-color: AppTheme.surface;
            sidebar-color: AppTheme.surface;
            navigate(scope, direction) => { root.navigate(scope, direction); }
            select-date(date) => { root.select-date(date); }
        }
    }
}

struct English;

impl date_fields::FieldText for English {
    fn date(&self, date: NaiveDate) -> String {
        date.format("%a, %b %-d, %Y").to_string()
    }
    fn parse_date(&self, _text: &str, _reference: NaiveDate) -> Option<NaiveDate> {
        None
    }
    fn month_title(&self, month: NaiveDate) -> String {
        month.format("%B %Y").to_string()
    }
    fn month_name(&self, month0: u32) -> String {
        month0.to_string()
    }
    fn time(&self, minutes: u32) -> String {
        minutes.to_string()
    }
    fn parse_time(&self, _text: &str) -> Option<u32> {
        None
    }
    fn first_weekday(&self) -> Weekday {
        Weekday::Mon
    }
}

/// Its clock goes on by a second for each frame drawn.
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

/// The calendar's own state, as src/calendar.rs keeps it for the week's view.
struct State {
    month: NaiveDate,
    selected: NaiveDate,
}

fn show(ui: &Sidebar, state: &State) {
    let offset = state.month.weekday().num_days_from_monday();
    let first = state.month - Days::new(offset.into());
    let days = (0..42).map(|index| {
        let date = first + Days::new(index);
        CalendarDay {
            day: slint::format!("{}", date.day()),
            iso_date: slint::format!("{date}"),
            date_label: date.format("%a, %b %-d, %Y").to_string().into(),
            outside_month: date.month() != state.month.month(),
            is_selected: date == state.selected,
            is_today: date == day("2026-10-08"),
            ..Default::default()
        }
    });
    ui.set_days(ModelRc::new(VecModel::from_iter(days)));
    ui.set_month_title(state.month.format("%B %Y").to_string().into());
    ui.set_selected_date(slint::format!("{}", state.selected));
}

fn day(iso: &str) -> NaiveDate {
    iso.parse().unwrap()
}

struct Calendar {
    ui: Sidebar,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    state: Rc<RefCell<State>>,
}

impl Calendar {
    /// The week of Thursday, October 22, 2026, after a press on "New event".
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = Sidebar::new().unwrap();
        date_fields_ui::install(&ui, || Rc::new(English));
        date_fields_ui::set_today(&ui, day("2026-10-08"));
        let state = Rc::new(RefCell::new(State {
            month: day("2026-10-01"),
            selected: day("2026-10-22"),
        }));
        show(&ui, &state.borrow());
        let (weak, turned) = (ui.as_weak(), state.clone());
        ui.on_navigate(move |scope, direction| {
            assert_eq!(scope, "month");
            let mut state = turned.borrow_mut();
            let months = Months::new(direction.unsigned_abs());
            state.month = if direction < 0 {
                state.month - months
            } else {
                state.month + months
            };
            show(&weak.unwrap(), &state);
        });
        let (weak, opened) = (ui.as_weak(), state.clone());
        ui.on_select_date(move |date| {
            let selected = day(&date);
            let month = selected.with_day(1).unwrap();
            opened.replace(State { month, selected });
            show(&weak.unwrap(), &opened.borrow());
        });
        ui.show().unwrap();
        window.set_size(slint::PhysicalSize::new(1100, 800));
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let calendar = Self {
            ui,
            window,
            clock,
            state,
        };
        calendar.draw();
        calendar
    }

    fn draw(&self) -> Vec<Rgb8Pixel> {
        self.clock.set(self.clock.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        let size = self.window.size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    }

    fn save(&self, name: &str) {
        let pixels = self.draw();
        if let Some(directory) = std::env::var_os("FLECTAR_CALENDAR_SCREENSHOT_DIR") {
            let directory = std::path::PathBuf::from(directory);
            std::fs::create_dir_all(&directory).unwrap();
            let bytes: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            let size = self.window.size();
            image::save_buffer(
                directory.join(format!("{name}.png")),
                &bytes,
                size.width,
                size.height,
                image::ColorType::Rgb8,
            )
            .unwrap();
        }
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.window
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.window
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.draw();
    }

    fn with(&self, modifier: Key, key: Key) {
        let text: SharedString = modifier.into();
        self.window
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.key(key);
        self.window
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.draw();
    }

    fn find(&self, label: &str) -> ItemRc {
        let root = ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component());
        root.visit_descendants(|item| {
            if item.is_visible()
                && text(item, AccessibleStringProperty::Label).as_deref() == Some(label)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("no {label}"))
    }

    fn click(&self, label: &str) {
        let item = self.find(label);
        let size = item.geometry().size;
        let corner = item.map_to_window(item.geometry().origin);
        let position =
            LogicalPosition::new(corner.x + size.width / 2., corner.y + size.height / 2.);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.window.dispatch_event(event);
        }
        self.draw();
    }

    fn focused(&self) -> ItemRc {
        let window = WindowInner::from_pub(self.ui.window());
        window.focus_item.borrow().upgrade().expect("a focus")
    }

    /// The day a screen reader hears that the keys are on.
    fn keys_on(&self) -> String {
        let days = self.focused();
        let index = text(&days, AccessibleStringProperty::DelegateFocus).expect("the days");
        days.visit_descendants(|item| {
            if text(item, AccessibleStringProperty::ItemIndex).as_ref() == Some(&index) {
                ControlFlow::Break(text(item, AccessibleStringProperty::Label).unwrap())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_default()
    }

    fn tab_to_days(&self) {
        self.find("Next month");
        for _ in 0..20 {
            self.key(Key::Tab);
            if text(&self.focused(), AccessibleStringProperty::DelegateFocus).is_some() {
                return;
            }
        }
        panic!("Tab doesn't come to the days");
    }

    fn selected(&self) -> String {
        self.state.borrow().selected.to_string()
    }

    fn month(&self) -> String {
        self.state.borrow().month.format("%Y-%m").to_string()
    }
}

fn text(item: &ItemRc, property: AccessibleStringProperty) -> Option<String> {
    item.accessible_string_property(property)
        .map(|value| value.to_string())
}

#[test]
fn the_days_are_one_tab_stop_after_the_arrows() {
    let calendar = Calendar::new();
    let label = || {
        // A button's focus is in it, and its name around it.
        let mut item = Some(calendar.focused());
        while let Some(current) = item {
            if let Some(label) = text(&current, AccessibleStringProperty::Label) {
                return label;
            }
            item =
                current.parent_item(i_slint_core::item_tree::ParentItemTraversalMode::StopAtPopups);
        }
        String::new()
    };
    let mut stops = Vec::new();
    for _ in 0..6 {
        calendar.key(Key::Tab);
        stops.push(label());
    }
    let first = stops.iter().position(|stop| stop == "New event").unwrap();
    assert_eq!(
        stops[first..first + 4],
        ["New event", "Previous month", "Next month", "October 2026"]
    );
    // One more goes on past all of the days.
    assert_ne!(stops[first + 4], "October 2026", "{stops:?}");
}

#[test]
fn the_keys_move_through_the_days_and_open_one() {
    let calendar = Calendar::new();
    calendar.tab_to_days();
    assert_eq!(calendar.keys_on(), "Thu, Oct 22, 2026");
    calendar.save("small-month-light");
    for (key, day) in [
        (Key::RightArrow, "Fri, Oct 23, 2026"),
        (Key::DownArrow, "Fri, Oct 30, 2026"),
        (Key::Home, "Mon, Oct 26, 2026"),
        (Key::LeftArrow, "Sun, Oct 25, 2026"),
        (Key::UpArrow, "Sun, Oct 18, 2026"),
        (Key::Home, "Mon, Oct 12, 2026"),
        (Key::End, "Sun, Oct 18, 2026"),
    ] {
        calendar.key(key);
        assert_eq!(calendar.keys_on(), day);
    }
    calendar.ui.set_dark(true);
    calendar.save("small-month-dark");
    // Moving opens nothing.
    assert_eq!(calendar.selected(), "2026-10-22");
    calendar.key(Key::Return);
    assert_eq!(calendar.selected(), "2026-10-18");
    calendar.key(Key::RightArrow);
    calendar.key(Key::Space);
    assert_eq!(calendar.selected(), "2026-10-19");
    assert_eq!(calendar.keys_on(), "Mon, Oct 19, 2026");

    // A shortcut's keys go on to the app.
    calendar.with(Key::Control, Key::RightArrow);
    assert_eq!(calendar.keys_on(), "Mon, Oct 19, 2026");
}

#[test]
fn the_keys_turn_the_month() {
    let calendar = Calendar::new();
    calendar.tab_to_days();
    for (key, day, month) in [
        (Key::PageDown, "Sun, Nov 22, 2026", "2026-11"),
        (Key::DownArrow, "Sun, Nov 29, 2026", "2026-11"),
        (Key::DownArrow, "Sun, Dec 6, 2026", "2026-12"),
        (Key::PageUp, "Fri, Nov 6, 2026", "2026-11"),
        (Key::UpArrow, "Fri, Oct 30, 2026", "2026-10"),
    ] {
        calendar.key(key);
        assert_eq!(
            (calendar.keys_on(), calendar.month()),
            (day.into(), month.into())
        );
    }
    calendar.with(Key::Shift, Key::PageDown);
    assert_eq!(calendar.keys_on(), "Sat, Oct 30, 2027");
    calendar.with(Key::Shift, Key::PageUp);
    assert_eq!(calendar.keys_on(), "Fri, Oct 30, 2026");
    // The month turns without the day on screen.
    assert_eq!(calendar.selected(), "2026-10-22");

    // Turned in another way, it keeps the keys on a day it shows.
    calendar.ui.invoke_navigate("month".into(), -8);
    calendar.draw();
    assert_eq!(calendar.keys_on(), "Sat, Feb 28, 2026");
    // Tab comes back to the same day of the month shown.
    calendar.with(Key::Shift, Key::Tab);
    calendar.key(Key::Tab);
    assert_eq!(calendar.keys_on(), "Sun, Feb 22, 2026");
}

#[test]
fn a_press_or_a_screen_reader_still_opens_a_day() {
    let calendar = Calendar::new();
    calendar.click("Tue, Oct 13, 2026");
    assert_eq!(calendar.selected(), "2026-10-13");
    calendar
        .find("Wed, Oct 14, 2026")
        .accessible_action(&AccessibilityAction::Default);
    calendar.draw();
    assert_eq!(calendar.selected(), "2026-10-14");
    // The keys go on from a day pressed.
    calendar.tab_to_days();
    calendar.click("Tue, Oct 20, 2026");
    calendar.key(Key::RightArrow);
    assert_eq!(calendar.keys_on(), "Wed, Oct 21, 2026");
    // That turns the page for a day of another month, where the keys are too.
    calendar.click("Mon, Nov 2, 2026");
    assert_eq!(calendar.month(), "2026-11");
    assert_eq!(calendar.keys_on(), "Mon, Nov 2, 2026");
}
