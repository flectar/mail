//! An event's menu in the calendar (#2221): every view has it, it offers what
//! the event's details offer, and it does the same.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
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
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, SharedString};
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
    import { CalendarAgendaRow, CalendarBar, CalendarDay, CalendarEventRow, CalendarTimedBlock, CalendarWeekDay } from "../ui/models.slint";
    import { FunctionalCalendarView } from "../ui/components/calendar.slint";
    import { AppTheme } from "../ui/design-system.slint";
    export { CalendarAgendaNavigation } from "../ui/components/calendar-agenda.slint";
    export { EventDeletion } from "../ui/event-deletion.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { TouchFeedback } from "../ui/touch-feedback.slint";
    export component EventMenuHarness inherits Window {
        in property <[CalendarEventRow]> events;
        in property <[CalendarAgendaRow]> agenda;
        in property <string> view-mode: "week";
        in property <bool> compact;
        in property <bool> dark;
        // The rows of all-day events the week has.
        in property <int> week-lanes;
        in-out property <bool> editor-open;
        // What the calendar asked for, such as "edit 7 1000".
        callback asked(string);
        private property <CalendarEventRow> event: root.events[0];
        init => { Palette.color-scheme = ColorScheme.light; }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        FunctionalCalendarView {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            view-mode: root.view-mode;
            sidebar-collapsed: true;
            editor-open: root.editor-open;
            month-title: "December 2026";
            period-title: "Dec 14 – 20, 2026";
            week-lanes: root.week-lanes;
            week-days: [
                { weekday: "Mon", day: "14", date-label: "Monday", more-from: [0, 0, 2], events: root.events },
                { weekday: "Tue", day: "15", date-label: "Tuesday" }, { weekday: "Wed", day: "16", date-label: "Wednesday" },
                { weekday: "Thu", day: "17", date-label: "Thursday" }, { weekday: "Fri", day: "18", date-label: "Friday" },
                { weekday: "Sat", day: "19", date-label: "Saturday" }, { weekday: "Sun", day: "20", date-label: "Sunday" },
            ];
            timed-blocks: [{ event: root.event, column: 0, start-minutes: 600, end-minutes: 690, lanes: 1, lane-span: 1 }];
            month-days: [{ day: "1", date-label: "1 December" }];
            month-bars: [{ event: root.event, column: 1, span: 2 }];
            month-row-lanes: [1, 0, 0, 0, 0, 0];
            agenda-rows: root.agenda;
            agenda-event-count: root.agenda.length;
            selected-day-events: root.events;
            selected-date-has-events: true;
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
            edit-event(id, date) => { root.asked("edit " + id + " " + date); }
            duplicate-event(id, date) => { root.asked("duplicate " + id + " " + date); }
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

struct Page {
    ui: EventMenuHarness,
    window: Rc<MinimalSoftwareWindow>,
    asked: Rc<RefCell<Vec<String>>>,
}

fn event(id: i32) -> CalendarEventRow {
    CalendarEventRow {
        id,
        editable: true,
        deletable: true,
        title: if id == 7 { "Planning" } else { "Review" }.into(),
        calendar: "Work".into(),
        date_label: "Monday, 14 December".into(),
        detail: "10:00 – 11:30".into(),
        color: slint::Color::from_rgb_u8(0x42, 0x85, 0xf4),
        ..Default::default()
    }
}

impl Page {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = EventMenuHarness::new().unwrap();
        ui.global::<MotionSettings>().set_enabled(false);
        ui.global::<CalendarAgendaNavigation>()
            .on_index(|rows, key| {
                rows.iter()
                    .position(|row| row.key == key)
                    .map_or(-1, |at| at as i32)
            });
        let asked = Rc::new(RefCell::new(Vec::new()));
        let heard = asked.clone();
        ui.on_asked(move |what| heard.borrow_mut().push(what.trim_end().to_owned()));
        ui.window().set_size(slint::PhysicalSize::new(900, 720));
        ui.show().unwrap();
        let page = Self { ui, window, asked };
        page.show(event(7));
        page
    }

    /// The calendar with this event, and another for the lists.
    fn show(&self, shown: CalendarEventRow) {
        let events = ModelRc::from([shown.clone(), event(8)]);
        let day = CalendarAgendaRow {
            key: "day".into(),
            kind: "day".into(),
            date_label: "Monday".into(),
            next_event: 1,
            previous_event: -1,
            ..Default::default()
        };
        let row = CalendarAgendaRow {
            key: "event".into(),
            kind: "event".into(),
            time_label: "10:00".into(),
            offset: 68.,
            next_event: 1,
            previous_event: 1,
            event: shown,
            ..Default::default()
        };
        self.ui.set_events(events);
        self.ui.set_agenda(ModelRc::from([day, row]));
        self.wait(10);
    }

    fn view(&self, mode: &str) {
        self.ui.set_view_mode(mode.into());
        self.wait(20);
        self.draw(None);
    }

    fn draw(&self, name: Option<&str>) {
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            let size = self.window.size();
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            renderer.render(&mut pixels, size.width as usize);
            if let Some(name) = name
                && let Some(folder) = std::env::var_os("FLECTAR_EVENT_MENU_SCREENSHOT_DIR")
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

    /// The shown element whose name starts with `name`, in the topmost popup
    /// or, without one, in the window, and its middle in the window.
    fn find(&self, role: AccessibleRole, name: &str) -> Option<(ItemRc, LogicalPosition)> {
        let inner = WindowInner::from_pub(self.ui.window());
        let (root, at) = inner.active_popups().last().map_or_else(
            || (inner.component(), LogicalPoint::default()),
            |popup| {
                let at = match &popup.location {
                    i_slint_core::window::PopupWindowLocation::ChildWindow(at) => *at,
                    _ => LogicalPoint::default(),
                };
                (popup.component.clone(), at)
            },
        );
        ItemRc::new_root(root)
            .visit_descendants(|item| {
                let label = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.accessible_role() == role
                    && item.is_visible()
                    && label.is_some_and(|label| label.starts_with(name))
                {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .map(|item| {
                let place = item.geometry();
                let start = item.map_to_window(place.origin);
                let middle = LogicalPosition::new(
                    at.x + start.x + place.size.width / 2.,
                    at.y + start.y + place.size.height / 2.,
                );
                (item, middle)
            })
    }

    fn middle(&self, name: &str) -> LogicalPosition {
        self.find(AccessibleRole::Button, name)
            .unwrap_or_else(|| panic!("no {name:?} in the {} view", self.ui.get_view_mode()))
            .1
    }

    fn press(&self, position: LogicalPosition, button: PointerEventButton) {
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.ui.window().dispatch_event(event);
        }
        self.wait(20);
    }

    fn touch(&self, at: LogicalPosition, phase: TouchPhase) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(at.x, at.y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
    }

    fn key(&self, key: Key) {
        let text = SharedString::from(key);
        self.ui
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.ui
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.wait(20);
    }

    /// The menu's entries that can be chosen, or none while it is closed.
    fn menu(&self) -> Vec<String> {
        let inner = WindowInner::from_pub(self.ui.window());
        let Some(menu) = inner.active_popups().last().map(|p| p.component.clone()) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        ItemRc::new_root(menu).visit_descendants(|item| {
            let read = |property| item.accessible_string_property(property);
            if item.accessible_role() == AccessibleRole::Button
                && item.is_visible()
                && read(AccessibleStringProperty::Enabled).as_deref() != Some("false")
            {
                let label = read(AccessibleStringProperty::Label).unwrap_or_default();
                entries.push(label.to_string());
            }
            ControlFlow::<()>::Continue(())
        });
        entries
    }

    fn choose(&self, name: &str) {
        let (item, _) = self.find(AccessibleRole::Button, name).unwrap();
        item.accessible_action(&AccessibilityAction::Default);
        self.wait(20);
    }

    fn details_open(&self) -> bool {
        self.find(AccessibleRole::Groupbox, "Event details")
            .is_some()
    }

    fn take_asked(&self) -> Vec<String> {
        self.asked.take()
    }
}

const ALL: [&str; 3] = ["Edit", "Duplicate", "Delete…"];
const EVENT: &str = "View details for Planning";

/// A right click opens the menu in each view and leaves the details closed,
/// and a click still opens the details.
#[test]
fn a_right_click_opens_the_menu_in_every_view() {
    let page = Page::new();
    for mode in ["day", "week", "month", "agenda"] {
        page.view(mode);
        page.press(page.middle(EVENT), PointerEventButton::Right);
        page.draw(Some(&format!("menu-{mode}")));
        page.ui.set_dark(true);
        page.wait(20);
        page.draw(Some(&format!("menu-{mode}-dark")));
        page.ui.set_dark(false);
        page.wait(20);
        assert_eq!(page.menu(), ALL, "{mode}");
        page.key(Key::Escape);
        assert!(page.menu().is_empty(), "{mode}");
        assert!(!page.details_open(), "{mode}");
        page.press(page.middle(EVENT), PointerEventButton::Left);
        assert!(page.details_open(), "{mode}");
        page.key(Key::Escape);
    }
    assert!(page.take_asked().is_empty());
}

/// The list of a busy day stays open under the menu of one of its events, and
/// goes once something is chosen there.
#[test]
fn the_list_of_a_busy_day_has_the_menu_too() {
    let page = Page::new();
    page.ui.set_week_lanes(4);
    page.draw(None);
    page.press(page.middle("Show all events"), PointerEventButton::Left);
    page.press(
        page.middle("View details for Review"),
        PointerEventButton::Right,
    );
    page.draw(Some("menu-busy-day"));
    assert_eq!(page.menu(), ALL);
    page.key(Key::Escape);
    page.press(
        page.middle("View details for Review"),
        PointerEventButton::Right,
    );
    page.choose("Duplicate");
    assert_eq!(page.take_asked(), ["duplicate 8"]);
    assert!(page.menu().is_empty());
}

/// The menu and the details offer the same for an event, whatever the rights.
#[test]
fn the_menu_offers_what_the_details_offer() {
    let page = Page::new();
    for (editable, deletable, removable) in [
        (true, true, false),
        (true, false, false),
        (false, false, true),
        (false, false, false),
    ] {
        page.show(CalendarEventRow {
            editable,
            deletable,
            removable,
            status: if removable { "CANCELLED" } else { "" }.into(),
            ..event(7)
        });
        page.press(page.middle(EVENT), PointerEventButton::Right);
        page.draw(Some(&format!("rights-{editable}-{deletable}-{removable}")));
        let menu = page.menu();
        page.key(Key::Escape);
        page.press(page.middle(EVENT), PointerEventButton::Left);
        let details = ["Edit", "Delete", "Remove from calendar"]
            .into_iter()
            .filter(|label| page.find(AccessibleRole::Button, label).is_some());
        let mut expected: Vec<_> = details
            .map(|label| label.replace("Delete", "Delete…"))
            .collect();
        let copy = usize::from(editable);
        expected.insert(copy, "Duplicate".into());
        assert_eq!(menu, expected);
        page.key(Key::Escape);
    }
}

/// Edit and Duplicate act at once, for the date whose menu it is. Delete asks
/// first, as in the details, and a cancelled event just leaves the calendar.
#[test]
fn the_menu_does_what_the_details_do() {
    let page = Page::new();
    page.show(CalendarEventRow {
        recurrence: "FREQ=DAILY".into(),
        recurrence_id: "1000".into(),
        ..event(7)
    });
    for (entry, asked) in [("Edit", "edit 7 1000"), ("Duplicate", "duplicate 7 1000")] {
        page.press(page.middle(EVENT), PointerEventButton::Right);
        page.choose(entry);
        assert_eq!(page.take_asked(), [asked]);
        assert!(!page.details_open());
    }
    page.press(page.middle(EVENT), PointerEventButton::Right);
    // The question names the event, as others can be beside it.
    page.ui
        .global::<EventDeletion>()
        .on_short_title(|title| format!("{title} in one line").into());
    let named = || {
        page.find(AccessibleRole::Text, "Planning in one line")
            .is_some()
    };
    assert!(!named());
    page.choose("Delete…");
    page.draw(Some("delete-question"));
    assert!(named());
    assert!(page.take_asked().is_empty());
    page.choose("Keep event");
    assert!(!named());
    assert!(page.take_asked().is_empty());
    page.press(page.middle(EVENT), PointerEventButton::Right);
    page.choose("Delete…");
    page.choose("Delete this event");
    assert_eq!(page.take_asked(), ["delete 7 1000"]);

    page.show(CalendarEventRow {
        editable: false,
        deletable: false,
        removable: true,
        status: "CANCELLED".into(),
        ..event(7)
    });
    page.press(page.middle(EVENT), PointerEventButton::Right);
    page.choose("Remove from calendar");
    assert_eq!(page.take_asked(), ["delete 7"]);
}

/// A finger that holds still opens the menu, and lifting it isn't a tap. One
/// that moves on scrolls.
#[test]
fn a_held_finger_opens_the_menu() {
    let page = Page::new();
    for (compact, mode) in [(false, "week"), (true, "month"), (true, "agenda")] {
        page.ui.set_compact(compact);
        let width = if compact { 390 } else { 900 };
        page.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, 720));
        page.view(mode);
        let at = page.middle(EVENT);
        page.touch(at, TouchPhase::Started);
        page.wait(900);
        assert_eq!(page.menu(), ALL, "{mode}");
        page.touch(at, TouchPhase::Ended);
        page.wait(20);
        page.draw(Some(&format!("held-{mode}")));
        assert_eq!(page.menu(), ALL, "{mode}");
        page.key(Key::Escape);
        assert!(!page.details_open(), "{mode}");

        page.touch(at, TouchPhase::Started);
        page.wait(150);
        let moved = LogicalPosition::new(at.x, at.y + 30.);
        page.touch(moved, TouchPhase::Moved);
        page.wait(900);
        assert!(page.menu().is_empty(), "{mode}");
        page.touch(moved, TouchPhase::Ended);
        page.wait(1000);
        assert!(!page.details_open(), "{mode}");
    }
}

/// In the agenda the menu key opens it for the event the arrow keys chose,
/// and the agenda has the keys again after the question before a deletion.
#[test]
fn the_menu_key_opens_it_in_the_agenda() {
    let page = Page::new();
    page.view("agenda");
    page.ui.set_editor_open(true);
    page.wait(20);
    page.ui.set_editor_open(false);
    page.wait(20);
    // Without an event chosen there is no menu.
    page.key(Key::Menu);
    assert!(page.menu().is_empty());
    page.key(Key::DownArrow);
    page.key(Key::Menu);
    page.draw(Some("menu-key"));
    assert_eq!(page.menu(), ALL);
    page.choose("Delete…");
    page.key(Key::Escape);
    assert!(page.take_asked().is_empty());
    page.key(Key::Menu);
    assert_eq!(page.menu(), ALL);
    page.choose("Edit");
    assert_eq!(page.take_asked(), ["edit 7"]);
}
