//! Drives the calendar event editor and its date and time fields without an
//! account or a display: typing, the pickers' keys and clicks, the end that
//! follows the start, mistakes, and what a save takes. The fields' Rust side
//! is the app's own (src/date_fields_ui.rs, src/calendar_editor_times.rs),
//! with English formats standing in for the UI language's.
use chrono::{Datelike, NaiveDate, Weekday};
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::Flickable;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Model, Rgb8Pixel, SharedString};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

#[path = "../src/calendar_editor.rs"]
#[allow(dead_code)]
mod calendar_editor;
#[path = "../src/calendar_editor_times.rs"]
#[allow(dead_code)]
mod calendar_editor_times;
#[path = "../src/calendar_zones.rs"]
#[allow(dead_code)]
mod calendar_zones;
#[path = "../src/date_fields.rs"]
#[allow(dead_code)]
mod date_fields;
#[path = "../src/date_fields_ui.rs"]
#[allow(dead_code)]
mod date_fields_ui;
#[path = "../src/keyboard_keys.rs"]
mod keyboard_keys;

use calendar_editor::EditorTiming;
use date_fields::FieldText;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    import { CalendarEventDialog } from "../ui/dialogs/calendar-event-dialog.slint";
    export { CalendarEditorForm } from "../ui/components/calendar-editor-extras.slint";
    export { CalendarDescription } from "../ui/components/calendar-description.slint";
    export { CalendarEditorCalendars, CalendarEditorProblem, CalendarEditorTarget, CalendarEditorTimes } from "../ui/dialogs/calendar-event-dialog.slint";
    export { DateGridDay, DateStep, DateTimeFields } from "../ui/components/date-time-fields.slint";
    export { KeyChord, KeyboardKeys } from "../ui/components/kbd.slint";
    import { PopupMenuSpace } from "../ui/components/popup-menu.slint";
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export component CalendarEditorHarness inherits Window {
        preferred-width: 800px;
        preferred-height: 720px;
        in-out property <bool> dark: false;
        in-out property <bool> open: true;
        in property <bool> compact;
        in property <bool> editing;
        in property <bool> repeats;
        in-out property <string> event-title: "Planning session";
        in-out property <string> location;
        callback saved(bool);
        init => {
            Palette.color-scheme = ColorScheme.light;
            PopupMenuSpace.window-width = self.width;
            PopupMenuSpace.window-height = self.height;
        }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        changed width => { PopupMenuSpace.window-width = self.width; }
        changed height => { PopupMenuSpace.window-height = self.height; }
        background: AppTheme.surface;
        CalendarEventDialog {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            accent: AppTheme.accent;
            border: AppTheme.border;
            border-subtle: AppTheme.border-subtle;
            control-bg: AppTheme.control-bg;
            muted-text: AppTheme.muted;
            title-color: AppTheme.heading;
            calendar_editor_open <=> root.open;
            calendar_event_editing: root.editing;
            calendar_event_title <=> root.event-title;
            calendar_event_location <=> root.location;
            calendar_event_repeats: root.repeats;
            calendar_event_opened_date: "2026-12-10";
            calendar-save-event(series) => { root.saved(series); }
        }
    }
}

/// English dates and a 12-hour clock, as the app writes them before a
/// translation loads ("Thu, Dec 10, 2026", "9:30 AM").
struct English;

impl FieldText for English {
    fn date(&self, date: NaiveDate) -> String {
        date.format("%a, %b %-d, %Y").to_string()
    }

    fn parse_date(&self, text: &str, reference: NaiveDate) -> Option<NaiveDate> {
        let text = text.trim();
        ["%Y-%m-%d", "%a, %b %d, %Y", "%b %d, %Y", "%b %d %Y"]
            .iter()
            .find_map(|format| NaiveDate::parse_from_str(text, format).ok())
            .or_else(|| {
                NaiveDate::parse_from_str(&format!("{text} {}", reference.year()), "%b %d %Y").ok()
            })
    }

    fn month_title(&self, month: NaiveDate) -> String {
        month.format("%B %Y").to_string()
    }

    fn month_name(&self, month0: u32) -> String {
        NaiveDate::from_ymd_opt(2026, month0 + 1, 1)
            .unwrap()
            .format("%b")
            .to_string()
    }

    fn time(&self, minutes: u32) -> String {
        let (hour, minute) = (minutes / 60, minutes % 60);
        let period = if hour < 12 { "AM" } else { "PM" };
        format!("{}:{minute:02} {period}", (hour + 11) % 12 + 1)
    }

    fn parse_time(&self, text: &str) -> Option<u32> {
        let text = text.trim().to_ascii_uppercase();
        let (clock, pm) = match text.strip_suffix("PM") {
            Some(clock) => (clock.trim().to_owned(), Some(true)),
            None => match text.strip_suffix("AM") {
                Some(clock) => (clock.trim().to_owned(), Some(false)),
                None => (text, None),
            },
        };
        let (hour, minute) = clock.split_once(':')?;
        let (hour, minute) = (hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?);
        let hour = match pm {
            Some(pm) if (1..=12).contains(&hour) => hour % 12 + if pm { 12 } else { 0 },
            Some(_) => return None,
            None => hour,
        };
        (hour < 24 && minute < 60).then_some(hour * 60 + minute)
    }

    fn first_weekday(&self) -> Weekday {
        Weekday::Mon
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);
thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

fn settle() {
    CLOCK.set(CLOCK.get() + Duration::from_millis(500));
    slint::platform::update_timers_and_animations();
}

fn render(window: &Rc<MinimalSoftwareWindow>, name: &str) {
    let size = window.size();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    // Theme changes start animations even with movement disabled. Settle two
    // frames on the platform's virtual clock, without sleeps or real windows.
    for _ in 0..2 {
        CLOCK.set(CLOCK.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        }));
    }
    if let Some(directory) = std::env::var_os("FLECTAR_CALENDAR_EDITOR_SCREENSHOT_DIR") {
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory).unwrap();
        let bytes: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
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

/// The shown control called `label`, in the open popups first.
fn labelled(ui: &CalendarEditorHarness, label: &str) -> Option<ItemRc> {
    find_label(ui, label, true)
}

fn find_label(ui: &CalendarEditorHarness, label: &str, visible: bool) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    let find = |root: ItemRc| {
        root.visit_descendants(|item| {
            if (!visible || item.is_visible())
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    };
    for popup in inner.active_popups().iter().rev() {
        if let Some(item) = find(ItemRc::new_root(popup.component.clone())) {
            return Some(item);
        }
    }
    find(ItemRc::new_root(inner.component()))
}

fn popup_open(ui: &CalendarEditorHarness) -> bool {
    !WindowInner::from_pub(ui.window())
        .active_popups()
        .is_empty()
}

fn description(ui: &CalendarEditorHarness, label: &str) -> String {
    labelled(ui, label)
        .unwrap_or_else(|| panic!("no control labelled {label}"))
        .accessible_string_property(AccessibleStringProperty::Description)
        .unwrap_or_default()
        .to_string()
}

fn value(ui: &CalendarEditorHarness, label: &str) -> String {
    labelled(ui, label)
        .unwrap_or_else(|| panic!("no control labelled {label}"))
        .accessible_string_property(AccessibleStringProperty::Value)
        .unwrap_or_default()
        .to_string()
}

fn click(ui: &CalendarEditorHarness, label: &str) {
    let item = labelled(ui, label).unwrap_or_else(|| panic!("no control labelled {label}"));
    let rect = item.geometry();
    let origin = item.map_to_native_window(rect.origin);
    let position = slint::LogicalPosition::new(
        origin.x + rect.size.width / 2.,
        origin.y + rect.size.height / 2.,
    );
    assert!(position.x >= 0. && position.y >= 0.);
    assert!(position.x < ui.window().size().width as f32);
    assert!(position.y < ui.window().size().height as f32);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    settle();
}

/// Scroll setup for controls deep in the production form (and for the shared
/// toolbar's horizontal viewport). Actual actions still use pointer/key input.
fn reveal(ui: &CalendarEditorHarness, label: &str) {
    let item =
        find_label(ui, label, false).unwrap_or_else(|| panic!("no control labelled {label}"));
    let mut parent = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(ancestor) = parent {
        if let Some(scroll) = ancestor.downcast::<Flickable>() {
            let rect = ancestor.geometry();
            let origin = ancestor.map_to_window(rect.origin);
            let target = item.geometry();
            let at = item.map_to_window(target.origin);
            let dx = if at.x < origin.x + 4. {
                origin.x + 4. - at.x
            } else if at.x + target.size.width > origin.x + rect.size.width - 4. {
                origin.x + rect.size.width - 4. - at.x - target.size.width
            } else {
                0.
            };
            let dy = if at.y < origin.y + 4. {
                origin.y + 4. - at.y
            } else if at.y + target.size.height > origin.y + rect.size.height - 4. {
                origin.y + rect.size.height - 4. - at.y - target.size.height
            } else {
                0.
            };
            scroll
                .content_x
                .set(i_slint_core::lengths::LogicalLength::new(
                    (scroll.content_x.get_internal().get() + dx).clamp(
                        (rect.size.width - scroll.content_width.get_internal().get()).min(0.),
                        0.,
                    ),
                ));
            scroll
                .content_y
                .set(i_slint_core::lengths::LogicalLength::new(
                    (scroll.content_y.get_internal().get() + dy).clamp(
                        (rect.size.height - scroll.content_height.get_internal().get()).min(0.),
                        0.,
                    ),
                ));
        }
        parent = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    settle();
}

fn key(ui: &CalendarEditorHarness, text: SharedString) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    settle();
}

fn with_modifier(ui: &CalendarEditorHarness, modifier: Key, text: SharedString) {
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: modifier.into(),
    });
    key(ui, text);
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: modifier.into(),
    });
}

/// Types `value` over the text of the field called `label`, without
/// leaving it.
fn type_over(ui: &CalendarEditorHarness, label: &str, value: &str) {
    click(ui, label);
    with_modifier(ui, Key::Control, "a".into());
    key(ui, value.into());
}

/// Types `value` into the field called `label` and presses Return.
fn enter(ui: &CalendarEditorHarness, label: &str, value: &str) {
    type_over(ui, label, value);
    key(ui, Key::Return.into());
}

#[derive(Clone, Debug, PartialEq)]
struct Saved {
    start: (String, i32),
    end: (String, i32),
    all_day: bool,
    series: bool,
}

fn times(ui: &CalendarEditorHarness) -> ((String, i32), (String, i32)) {
    let times = ui.global::<CalendarEditorTimes>();
    (
        (times.get_start_date().into(), times.get_start_minutes()),
        (times.get_end_date().into(), times.get_end_minutes()),
    )
}

fn show_times(
    ui: &CalendarEditorHarness,
    timing: &RefCell<EditorTiming>,
    start: (&str, i32),
    end: (&str, i32),
    all_day: bool,
) {
    timing.replace(if all_day {
        EditorTiming::new(Some(86_400_000), true)
    } else {
        EditorTiming::default()
    });
    calendar_editor_times::show(
        &ui.global::<CalendarEditorTimes>(),
        &calendar_editor::EditorFields {
            start_date: start.0.into(),
            start_minutes: start.1,
            end_date: end.0.into(),
            end_minutes: end.1,
            all_day,
        },
    );
    settle();
}

fn targets(ui: &CalendarEditorHarness, targets: Vec<CalendarEditorTarget>) {
    let calendars = ui.global::<CalendarEditorCalendars>();
    let labels: Vec<SharedString> = targets.iter().map(|target| target.label.clone()).collect();
    calendars.set_labels(slint::ModelRc::new(slint::VecModel::from(labels)));
    calendars.set_targets(slint::ModelRc::new(slint::VecModel::from(targets)));
    calendars.set_current_index(0);
    settle();
}

/// A zone is found by typing a part of it. The hours stay as they were typed and stand for
/// other moments then.
#[test]
fn a_time_zone_is_found_and_gives_the_hours_another_moment() {
    use flectar_mail_core::calendar::event_zones;
    const ZONE: &str = "Time zone";
    const END_ZONE: &str = "Time zone of the end";
    const DEVICE: &str = "This device's time zone";
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditorHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let timing = Rc::new(RefCell::new(EditorTiming::default()));
    calendar_editor_times::install(&ui, Rc::clone(&timing));
    date_fields_ui::install(&ui, || Rc::new(English));
    ui.window().set_size(slint::PhysicalSize::new(800, 720));
    show_times(
        &ui,
        &timing,
        ("2026-12-10", 9 * 60),
        ("2026-12-10", 10 * 60),
        false,
    );
    ui.show().unwrap();
    render(&window, "zones-device");
    let at = |zone: &str, hour: u32| {
        let wall = NaiveDate::from_ymd_opt(2026, 12, 10)
            .unwrap()
            .and_hms_opt(hour, 0, 0)
            .unwrap();
        event_zones::instant(zone, wall).unwrap()
    };
    let moments = || {
        let fields = calendar_editor_times::fields(&ui.global::<CalendarEditorTimes>());
        timing
            .borrow()
            .times(fields.start().unwrap(), fields.end().unwrap())
    };
    let find = |label: &str, query: &str| {
        reveal(&ui, label);
        click(&ui, label);
        for letter in query.chars() {
            key(&ui, letter.to_string().into());
        }
    };
    let hours = || {
        let ((_, start), (_, end)) = times(&ui);
        (start / 60, end / 60)
    };

    assert_eq!(value(&ui, ZONE), DEVICE);
    assert_eq!(description(&ui, ZONE), "");
    assert!(!timing.borrow().zones_changed());

    // Escape closes the picker alone.
    find(ZONE, "tok");
    render(&window, "zones-picker");
    key(&ui, Key::Escape.into());
    assert!(ui.get_open());
    assert_eq!(value(&ui, ZONE), DEVICE);

    find(ZONE, "tokyo");
    key(&ui, Key::Return.into());
    assert_eq!(value(&ui, ZONE), "Asia/Tokyo · UTC+09:00");
    assert_eq!(hours(), (9, 10));
    assert_eq!(
        moments(),
        Ok((at("Asia/Tokyo", 9), Some(at("Asia/Tokyo", 10))))
    );
    assert!(timing.borrow().zones_changed());
    // It says when that is here, unless it is the same.
    let here = calendar_editor::editor_wall(at("Asia/Tokyo", 9), "").unwrap();
    let same = here
        == NaiveDate::from_ymd_opt(2026, 12, 10)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
    assert_eq!(
        description(&ui, ZONE),
        if same {
            String::new()
        } else {
            format!("{} on this device", here.format("%a, %b %-d, %Y %-I:%M %p"))
        }
    );
    // The keyboard is back in the field, which a key opens again on the zone in use.
    key(&ui, Key::Return.into());
    assert!(labelled(&ui, "Search time zones").is_some());
    key(&ui, Key::Return.into());
    assert_eq!(value(&ui, ZONE), "Asia/Tokyo · UTC+09:00");

    // The end in another zone, where ten is before nine in the first.
    assert!(labelled(&ui, END_ZONE).is_none());
    reveal(&ui, "The end is in another time zone");
    click(&ui, "The end is in another time zone");
    assert_eq!(value(&ui, END_ZONE), "Asia/Tokyo · UTC+09:00");
    find(END_ZONE, "Sydney");
    key(&ui, Key::Return.into());
    assert_eq!(value(&ui, END_ZONE), "Australia/Sydney · UTC+11:00");
    assert_eq!(hours(), (9, 10));
    let problem = || ui.global::<CalendarEditorTimes>().get_problem();
    assert_eq!(problem(), CalendarEditorProblem::EndBeforeStart);
    reveal(&ui, "End time");
    enter(&ui, "End time", "1:00 PM");
    assert_eq!(problem(), CalendarEditorProblem::None);
    assert_eq!(
        moments(),
        Ok((at("Asia/Tokyo", 9), Some(at("Australia/Sydney", 13))))
    );
    reveal(&ui, END_ZONE);
    render(&window, "zones-two");
    // A later start takes the end along on the clock there.
    reveal(&ui, "Start time");
    enter(&ui, "Start time", "10:00 AM");
    assert_eq!(hours(), (10, 14));
    // Together again, the end is in the zone of the start.
    reveal(&ui, "The end is in another time zone");
    click(&ui, "The end is in another time zone");
    assert!(labelled(&ui, END_ZONE).is_none());
    assert_eq!(
        moments(),
        Ok((at("Asia/Tokyo", 10), Some(at("Asia/Tokyo", 14))))
    );

    // An all-day event is in none.
    reveal(&ui, "All day");
    click(&ui, "All day");
    assert!(labelled(&ui, ZONE).is_none());
    assert!(!timing.borrow().zones_changed());
}

/// A finger that rests on the description before it scrolls the form leaves the cursor
/// and the keyboard as they are. One that taps places the cursor as it lifts. One that holds
/// still does before that, and selects once it moves on.
#[test]
fn a_finger_scrolls_past_the_description_or_places_its_cursor() {
    const DESCRIPTION: &str = "Event description";
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditorHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.set_compact(true);
    ui.window().set_size(slint::PhysicalSize::new(390, 600));
    ui.show().unwrap();
    render(&window, "phone-finger");
    reveal(&ui, DESCRIPTION);
    render(&window, "phone-finger-description");
    let heard = Rc::new(RefCell::new(Vec::new()));
    let told = heard.clone();
    ui.global::<CalendarDescription>()
        .on_pointer(move |_, _, kind, _, _| told.borrow_mut().push(kind.to_string()));
    let top = || {
        let item = labelled(&ui, DESCRIPTION).expect("the description shows");
        item.map_to_window(item.geometry().origin).y
    };
    let writes = || {
        let focused = WindowInner::from_pub(ui.window())
            .focus_item
            .borrow()
            .upgrade();
        focused
            .and_then(|item| item.accessible_string_property(AccessibleStringProperty::Label))
            .is_some_and(|label| label == DESCRIPTION)
    };
    let finger = |y: f32, phase, then| {
        ui.window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(200.0, y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
        CLOCK.set(CLOCK.get() + Duration::from_millis(then));
        slint::platform::update_timers_and_animations();
    };

    let before = top();
    let start = before + 40.0;
    finger(start, TouchPhase::Started, 200);
    for step in 1..=10 {
        finger(start + 8.0 * step as f32, TouchPhase::Moved, 16);
    }
    finger(start + 80.0, TouchPhase::Ended, 16);
    render(&window, "phone-finger-scrolled");
    assert!(top() > before + 40.0, "the form didn't scroll");
    assert_eq!(heard.take(), ["cancel"]);
    assert!(!writes());

    let at = top() + 40.0;
    finger(at, TouchPhase::Started, 200);
    assert!(heard.borrow().is_empty() && !writes());
    finger(at, TouchPhase::Ended, 1000);
    assert_eq!(heard.take(), ["down", "up"]);
    assert!(writes(), "a tap goes on to the description");

    finger(at, TouchPhase::Started, 100);
    finger(at + 2.0, TouchPhase::Moved, 500);
    finger(at + 8.0, TouchPhase::Moved, 16);
    assert_eq!(heard.take(), ["down"]);
    finger(at + 20.0, TouchPhase::Moved, 16);
    finger(at + 20.0, TouchPhase::Ended, 16);
    assert_eq!(heard.take(), ["move", "up"]);
    ui.hide().unwrap();
}

#[test]
fn the_editor_takes_typed_and_picked_times() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditorHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.global::<KeyboardKeys>().on_chord(keyboard_keys::chord);
    let timing = Rc::new(RefCell::new(EditorTiming::default()));
    calendar_editor_times::install(&ui, Rc::clone(&timing));
    date_fields_ui::install(&ui, || Rc::new(English));
    // A Tuesday.
    date_fields_ui::set_today(&ui, NaiveDate::from_ymd_opt(2026, 12, 8).unwrap());
    targets(
        &ui,
        vec![
            CalendarEditorTarget {
                calendar_id: "8".into(),
                account_id: "2".into(),
                label: "Team · owner@calendar.example".into(),
                provider: "generic".into(),
                ..Default::default()
            },
            CalendarEditorTarget {
                calendar_id: "9".into(),
                account_id: "3".into(),
                label: "Home · me@calendar.example".into(),
                paused: true,
                provider: "generic".into(),
                ..Default::default()
            },
            CalendarEditorTarget {
                account_id: "0".into(),
                label: "Local calendar".into(),
                local: true,
                ..Default::default()
            },
            CalendarEditorTarget {
                calendar_id: "10".into(),
                account_id: "4".into(),
                label: "Family · them@calendar.example".into(),
                provider: "jmap".into(),
                plain_events_only: true,
                ..Default::default()
            },
            CalendarEditorTarget {
                calendar_id: "11".into(),
                account_id: "4".into(),
                shared: true,
                organizer: "Alice Example".into(),
                label: "Planning · Alice Example".into(),
                provider: "jmap".into(),
                ..Default::default()
            },
        ],
    );
    let saved = Rc::new(RefCell::new(Vec::<Saved>::new()));
    let category_requests = Rc::new(Cell::new(0));
    let requests = category_requests.clone();
    ui.global::<CalendarEditorForm>()
        .on_request_category_suggestions(move || {
            requests.set(requests.get() + 1);
        });
    let weak = ui.as_weak();
    let log = Rc::clone(&saved);
    ui.on_saved(move |series| {
        let ui = weak.upgrade().unwrap();
        let (start, end) = times(&ui);
        log.borrow_mut().push(Saved {
            start,
            end,
            all_day: ui.global::<CalendarEditorTimes>().get_all_day(),
            series,
        });
    });
    show_times(
        &ui,
        &timing,
        ("2026-12-10", 9 * 60),
        ("2026-12-10", 10 * 60),
        false,
    );
    ui.show().unwrap();

    // Every layout shows both rows, the phone's below its title.
    for (name, width, height, compact) in [
        ("desktop", 1320, 800, false),
        ("tablet", 768, 1024, true),
        ("phone", 390, 844, true),
    ] {
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        ui.set_compact(compact);
        for dark in [false, true] {
            ui.set_dark(dark);
            render(
                &window,
                &format!("{name}-{}", if dark { "dark" } else { "light" }),
            );
            for label in [
                "Event title",
                "Start date",
                "Start time",
                "End date",
                "End time",
            ] {
                assert!(labelled(&ui, label).is_some(), "{label} in {name}");
            }
            assert!(labelled(&ui, "Thu, Dec 10, 2026").is_none());
            if compact {
                let title = labelled(&ui, "Event title").unwrap();
                assert!(title.map_to_window(title.geometry().origin).y < 128.);
            }
            click(&ui, "Create");
            assert_eq!(
                saved.borrow().last(),
                Some(&Saved {
                    start: ("2026-12-10".into(), 9 * 60),
                    end: ("2026-12-10".into(), 10 * 60),
                    all_day: false,
                    series: true,
                })
            );
        }
    }

    ui.window().set_size(slint::PhysicalSize::new(1320, 1000));
    ui.set_compact(false);
    ui.set_dark(false);

    // Only a paused calendar and this device say where the event goes.
    let caption =
        "Sync is paused for this calendar. Changes wait until you turn it back on in Settings.";
    let device = "Saved only on this device. Not synced to a calendar server.";
    assert!(labelled(&ui, caption).is_none() && labelled(&ui, device).is_none());
    ui.global::<CalendarEditorCalendars>().set_current_index(1);
    settle();
    assert!(labelled(&ui, caption).is_some());
    render(&window, "paused-calendar");
    ui.global::<CalendarEditorCalendars>().set_current_index(2);
    settle();
    assert!(labelled(&ui, device).is_some() && labelled(&ui, caption).is_none());
    assert!(labelled(&ui, "Attendees").is_none());
    // Someone else's calendar where the user adds only plain events says who
    // invites there, in the place of the attendees.
    let owner = "You don't have permission to invite people in this calendar.";
    assert!(labelled(&ui, owner).is_none());
    ui.global::<CalendarEditorCalendars>().set_current_index(3);
    settle();
    assert!(labelled(&ui, owner).is_some() && labelled(&ui, "Attendees").is_none());
    render(&window, "plain-events-only");
    // Where the user may, the invitations are the owner's.
    let sender = "Invitations for events you create here are sent from Alice Example.";
    ui.global::<CalendarEditorCalendars>().set_current_index(4);
    settle();
    assert!(labelled(&ui, sender).is_some() && labelled(&ui, "Attendees").is_some());
    render(&window, "someone-elses");
    ui.global::<CalendarEditorCalendars>().set_current_index(0);
    settle();
    assert!(labelled(&ui, owner).is_none() && labelled(&ui, "Attendees").is_some());
    assert!(labelled(&ui, sender).is_none());
    click(&ui, "Calendar");
    key(&ui, Key::DownArrow.into());
    key(&ui, Key::Return.into());
    assert_eq!(category_requests.get(), 1);
    click(&ui, "Calendar");
    key(&ui, Key::Home.into());
    key(&ui, Key::Return.into());
    assert_eq!(category_requests.get(), 2);

    // A typed start moves the end along, keeping the hour.
    assert!(labelled(&ui, "Keep duration when changing the start").is_none());
    enter(&ui, "Start date", "Dec 11");
    assert_eq!(
        times(&ui),
        (("2026-12-11".into(), 540), ("2026-12-11".into(), 600))
    );
    assert!(labelled(&ui, "Fri, Dec 11, 2026").is_none());
    enter(&ui, "Start time", "11:30 am");
    assert_eq!(
        times(&ui),
        (("2026-12-11".into(), 690), ("2026-12-11".into(), 750))
    );
    // The fields show what they read in their own words.
    assert_eq!(
        labelled(&ui, "Start time")
            .unwrap()
            .accessible_string_property(AccessibleStringProperty::Value)
            .as_deref(),
        Some("11:30 AM")
    );

    // The app asks before it ends while a date's or a time's text says
    // something that the form doesn't hold.
    let unread = || ui.global::<CalendarEditorForm>().get_unread_times();
    assert!(!unread());
    type_over(&ui, "Start time", "11:3");
    assert!(unread());
    type_over(&ui, "Start time", "11:30 am");
    assert!(!unread(), "it says the same as before");
    key(&ui, Key::Tab.into());
    assert!(!unread());

    // A date that isn't one stays for correction and says what to type,
    // and the editor doesn't save it.
    let date_hint = "Enter a date such as Tue, Dec 8, 2026";
    enter(&ui, "Start date", "Dec 41");
    assert!(unread());
    assert_eq!(description(&ui, "Start date"), date_hint);
    assert!(labelled(&ui, date_hint).is_some());
    render(&window, "typed-date-mistake");
    let count = saved.borrow().len();
    click(&ui, "Create");
    assert_eq!(saved.borrow().len(), count);
    assert_eq!(times(&ui).0.0, "2026-12-11");
    // The mistake goes away as soon as the text is right, before it's read.
    type_over(&ui, "Start date", "Dec 12");
    assert!(labelled(&ui, date_hint).is_none());
    assert!(unread());
    key(&ui, Key::Tab.into());
    assert!(!unread());
    assert_eq!(
        times(&ui),
        (("2026-12-12".into(), 690), ("2026-12-12".into(), 750))
    );
    // The end date's uncommitted text must also block Save, without replacing
    // its last valid ISO value or discarding what was typed.
    type_over(&ui, "End date", "Dec 41");
    let count = saved.borrow().len();
    click(&ui, "Create");
    assert_eq!(saved.borrow().len(), count);
    assert_eq!(description(&ui, "End date"), date_hint);
    assert_eq!(times(&ui).1.0, "2026-12-12");
    render(&window, "invalid-end-date-save-blocked");
    enter(&ui, "End date", "Dec 12");

    let time_hint = "Enter a time such as 9:30 AM";
    enter(&ui, "End time", "25:00");
    assert!(labelled(&ui, time_hint).is_some());
    assert_eq!(description(&ui, "End time"), time_hint);
    enter(&ui, "End time", "1:00 PM");
    assert!(labelled(&ui, time_hint).is_none());
    assert_eq!(times(&ui).1, ("2026-12-12".into(), 13 * 60));

    // An end set before the start says so, and moving the start fixes it,
    // keeping the length the event had.
    let order = "Choose an end date and time after the start.";
    enter(&ui, "End time", "10:00 AM");
    assert_eq!(
        ui.global::<CalendarEditorTimes>().get_problem(),
        CalendarEditorProblem::EndBeforeStart
    );
    assert!(labelled(&ui, order).is_some());
    // Both end fields are marked, and read it out.
    assert_eq!(description(&ui, "End date"), order);
    assert_eq!(description(&ui, "End time"), order);
    assert_eq!(description(&ui, "Start time"), "");
    render(&window, "end-before-start");
    // Creating moves to the end time instead of saving.
    let count = saved.borrow().len();
    click(&ui, "Create");
    assert_eq!(saved.borrow().len(), count);
    with_modifier(&ui, Key::Control, "a".into());
    key(&ui, "10:15 AM".into());
    key(&ui, Key::Return.into());
    assert_eq!(times(&ui).1, ("2026-12-12".into(), 10 * 60 + 15));
    assert_eq!(
        ui.global::<CalendarEditorTimes>().get_problem(),
        CalendarEditorProblem::EndBeforeStart
    );
    enter(&ui, "Start time", "9:00 AM");
    assert_eq!(
        ui.global::<CalendarEditorTimes>().get_problem(),
        CalendarEditorProblem::None
    );
    assert!(labelled(&ui, order).is_none());
    assert_eq!(description(&ui, "End time"), "");
    assert_eq!(
        times(&ui),
        (("2026-12-12".into(), 540), ("2026-12-12".into(), 630))
    );

    // The date picker opens from the keyboard on the field's date, and the
    // keys of the WAI-ARIA date picker move through it.
    click(&ui, "Start date");
    key(&ui, Key::DownArrow.into());
    assert!(popup_open(&ui));
    assert!(labelled(&ui, "December 2026").is_some());
    render(&window, "date-picker-keys");
    key(&ui, Key::RightArrow.into());
    key(&ui, Key::DownArrow.into());
    key(&ui, Key::End.into());
    with_modifier(&ui, Key::Shift, Key::PageDown.into());
    key(&ui, Key::PageUp.into());
    assert!(labelled(&ui, "November 2027").is_some());
    key(&ui, Key::Return.into());
    assert!(!popup_open(&ui));
    // Saturday the 12th, a day and a week on is the 20th, its week ends on
    // the 20th, a year on and a month back is November 20, 2027.
    assert_eq!(
        times(&ui),
        (("2027-11-20".into(), 540), ("2027-11-20".into(), 630))
    );
    // Escape closes it as it was.
    key(&ui, Key::DownArrow.into());
    key(&ui, Key::LeftArrow.into());
    key(&ui, Key::Escape.into());
    assert!(!popup_open(&ui));
    assert_eq!(times(&ui).0.0, "2027-11-20");

    // With the pointer: a day, the months, and Today.
    show_times(
        &ui,
        &timing,
        ("2026-12-10", 9 * 60),
        ("2026-12-10", 10 * 60),
        false,
    );
    click(&ui, "Choose end date");
    assert!(popup_open(&ui));
    render(&window, "date-picker-light");
    click(&ui, "Mon, Dec 14, 2026");
    assert!(!popup_open(&ui));
    assert_eq!(
        times(&ui),
        (("2026-12-10".into(), 540), ("2026-12-14".into(), 600))
    );
    click(&ui, "Choose start date");
    click(&ui, "December 2026");
    render(&window, "date-picker-months");
    click(&ui, "Next year");
    click(&ui, "March 2027");
    assert!(labelled(&ui, "March 2027").is_some());
    click(&ui, "Wed, Mar 3, 2027");
    // Moving the start keeps the four days and an hour the event lasts.
    assert_eq!(
        times(&ui),
        (("2027-03-03".into(), 540), ("2027-03-07".into(), 600))
    );
    click(&ui, "Choose start date");
    click(&ui, "Next month");
    assert!(labelled(&ui, "April 2027").is_some());
    click(&ui, "Today");
    assert!(labelled(&ui, "December 2026").is_some());
    key(&ui, Key::Return.into());
    assert_eq!(times(&ui).0.0, "2026-12-08");
    ui.set_dark(true);
    click(&ui, "Choose start date");
    render(&window, "date-picker-dark");
    key(&ui, Key::Escape.into());
    ui.set_dark(false);

    // The time list opens on the nearest time.
    show_times(
        &ui,
        &timing,
        ("2026-12-10", 9 * 60 + 7),
        ("2026-12-10", 10 * 60 + 7),
        false,
    );
    click(&ui, "Choose start time");
    assert!(popup_open(&ui));
    render(&window, "time-list");
    key(&ui, Key::Return.into());
    assert_eq!(
        times(&ui),
        (("2026-12-10".into(), 540), ("2026-12-10".into(), 600))
    );
    show_times(
        &ui,
        &timing,
        ("2026-12-10", 9 * 60 + 8),
        ("2026-12-10", 10 * 60 + 8),
        false,
    );
    click(&ui, "Start time");
    key(&ui, Key::DownArrow.into());
    key(&ui, Key::DownArrow.into());
    key(&ui, Key::Return.into());
    assert_eq!(
        times(&ui),
        (("2026-12-10".into(), 570), ("2026-12-10".into(), 630))
    );
    // The list shows the times around the end's, 10:30 AM.
    click(&ui, "Choose end time");
    assert!(labelled(&ui, "4:00 PM").is_none());
    click(&ui, "11:00 AM");
    assert_eq!(times(&ui).1, ("2026-12-10".into(), 11 * 60));
    ui.set_dark(true);
    click(&ui, "Choose end time");
    render(&window, "time-list-dark");
    key(&ui, Key::Escape.into());
    assert_eq!(times(&ui).1, ("2026-12-10".into(), 11 * 60));
    ui.set_dark(false);

    // All day hides the times and keeps them for when it's turned off.
    click(&ui, "All day");
    assert!(ui.global::<CalendarEditorTimes>().get_all_day());
    assert!(labelled(&ui, "Start time").is_none());
    assert!(labelled(&ui, "End time").is_none());
    render(&window, "all-day");
    enter(&ui, "Start date", "Dec 11");
    assert_eq!(
        times(&ui),
        (("2026-12-11".into(), 570), ("2026-12-11".into(), 660))
    );
    click(&ui, "Create");
    assert_eq!(
        saved.borrow().last(),
        Some(&Saved {
            start: ("2026-12-11".into(), 570),
            end: ("2026-12-11".into(), 660),
            all_day: true,
            series: true,
        })
    );
    click(&ui, "All day");
    assert!(labelled(&ui, "End time").is_some());

    // A phone opens the picker in the middle of the screen.
    ui.window().set_size(slint::PhysicalSize::new(390, 844));
    ui.set_compact(true);
    show_times(
        &ui,
        &timing,
        ("2026-12-10", 9 * 60),
        ("2026-12-10", 10 * 60),
        false,
    );
    for dark in [false, true] {
        ui.set_dark(dark);
        click(&ui, "Choose start date");
        render(
            &window,
            &format!("phone-date-picker-{}", if dark { "dark" } else { "light" }),
        );
        let day = labelled(&ui, "Fri, Dec 11, 2026").unwrap();
        assert!(day.geometry().size.width >= 44.);
        click(&ui, "Fri, Dec 11, 2026");
        assert_eq!(times(&ui).0.0, "2026-12-11");
        show_times(
            &ui,
            &timing,
            ("2026-12-10", 9 * 60),
            ("2026-12-10", 10 * 60),
            false,
        );
    }
    ui.set_dark(false);
    ui.window().set_size(slint::PhysicalSize::new(1320, 1000));
    ui.set_compact(false);

    // A repeating event asks what the change is for, unless it moved day.
    show_times(
        &ui,
        &timing,
        ("2026-12-10", 9 * 60),
        ("2026-12-10", 10 * 60),
        false,
    );
    ui.set_editing(true);
    ui.set_repeats(true);
    let count = saved.borrow().len();
    click(&ui, "Save");
    render(&window, "series-question");
    assert_eq!(saved.borrow().len(), count);
    click(&ui, "This event");
    assert!(!saved.borrow().last().unwrap().series);
    click(&ui, "Save");
    click(&ui, "All events");
    assert!(saved.borrow().last().unwrap().series);
    enter(&ui, "Start date", "Dec 11");
    click(&ui, "Save");
    assert!(!saved.borrow().last().unwrap().series);
    ui.set_repeats(false);
    // The full form uses production controls, not a second mock-up. Scrolling
    // reaches its extra fields without moving the fixed Save/Cancel actions.
    ui.window().set_size(slint::PhysicalSize::new(1320, 1000));
    ui.set_compact(false);
    ui.global::<CalendarEditorTimes>().set_all_day(false);
    ui.set_dark(false);
    render(&window, "extras-before-scroll");
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(660., 150.),
        delta_x: 0.,
        delta_y: -350.,
    });
    render(&window, "extras-categories");
    enter(&ui, "Categories", "Work; Planning");
    assert_eq!(
        ui.global::<CalendarEditorForm>().get_categories(),
        "Work; Planning"
    );
    click(&ui, "Repeat");
    key(&ui, Key::Home.into());
    key(&ui, Key::DownArrow.into());
    key(&ui, Key::Return.into());
    assert_eq!(ui.global::<CalendarEditorForm>().get_repeat_index(), 1);
    render(&window, "extras-recurrence");
    // Weekly rules expose individual days instead of a raw RRULE field.
    ui.global::<CalendarEditorForm>().set_repeat_index(2);
    settle();
    reveal(&ui, "Wed");
    click(&ui, "Wed");
    assert!(
        ui.global::<CalendarEditorForm>()
            .get_weekdays()
            .row_data(2)
            .unwrap()
    );
    assert!(labelled(&ui, "Recurrence rule").is_none());
    render(&window, "extras-weekdays");
    // The interval's unit follows its number. Every weekday and every two
    // weeks have an interval of their own, so the field leaves with them.
    let exists = |label: &str| find_label(&ui, label, false).is_some();
    assert!(exists("week"));
    ui.global::<CalendarEditorForm>().set_interval("2".into());
    settle();
    assert!(exists("weeks") && !exists("week"));
    for preset in [3, 4] {
        ui.global::<CalendarEditorForm>().set_repeat_index(preset);
        settle();
        assert!(!exists("Repeat interval"), "{preset}");
    }
    ui.global::<CalendarEditorForm>().set_interval("1".into());
    ui.global::<CalendarEditorForm>().set_repeat_index(2);
    // The boxes start on the first day of the week, in one row on desktops.
    ui.global::<DateTimeFields>().set_first_weekday(6);
    settle();
    reveal(&ui, "Sun");
    let at = |label: &str| {
        let item = labelled(&ui, label).unwrap();
        item.map_to_window(item.geometry().origin)
    };
    assert!(at("Sun").x < at("Mon").x && at("Mon").x < at("Sat").x);
    assert_eq!(at("Sun").y, at("Sat").y);
    ui.global::<DateTimeFields>().set_first_weekday(0);
    settle();
    ui.global::<CalendarEditorForm>().set_repeat_index(5);
    settle();
    reveal(&ui, "Monthly repeat pattern");
    click(&ui, "Monthly repeat pattern");
    key(&ui, Key::End.into());
    key(&ui, Key::Return.into());
    assert_eq!(ui.global::<CalendarEditorForm>().get_monthly_mode(), 1);
    reveal(&ui, "Week of the month");
    click(&ui, "Week of the month");
    key(&ui, Key::Home.into());
    for _ in 0..5 {
        key(&ui, Key::DownArrow.into());
    }
    key(&ui, Key::Return.into());
    assert_eq!(ui.global::<CalendarEditorForm>().get_month_ordinal(), 5);
    render(&window, "extras-monthly-weekday");

    // The repeat end uses the same localized typed-date and picker contract.
    ui.global::<CalendarEditorForm>().set_end_index(2);
    ui.global::<CalendarEditorForm>()
        .set_until("2026-12-20".into());
    settle();
    reveal(&ui, "Last repeat date");
    enter(&ui, "Last repeat date", "Dec 24");
    assert_eq!(ui.global::<CalendarEditorForm>().get_until(), "2026-12-24");
    reveal(&ui, "Choose last repeat date");
    click(&ui, "Choose last repeat date");
    assert!(popup_open(&ui));
    render(&window, "extras-last-repeat-picker");
    click(&ui, "Mon, Dec 28, 2026");
    assert_eq!(ui.global::<CalendarEditorForm>().get_until(), "2026-12-28");
    reveal(&ui, "Last repeat date");
    type_over(&ui, "Last repeat date", "Dec 41");
    let count = saved.borrow().len();
    click(&ui, "Save");
    assert_eq!(
        saved.borrow().len(),
        count,
        "Save commits and rejects invalid repeat dates"
    );
    reveal(&ui, "Last repeat date");
    enter(&ui, "Last repeat date", "Dec 29");
    assert_eq!(ui.global::<CalendarEditorForm>().get_until(), "2026-12-29");
    render(&window, "extras-localized-last-repeat");

    ui.global::<CalendarEditorForm>()
        .set_category_suggestions(slint::ModelRc::new(slint::VecModel::from(vec![
            "Work".into(),
            "Planning".into(),
            "Personal".into(),
        ])));
    let selected_categories = Rc::new(RefCell::new(Vec::new()));
    let selected = selected_categories.clone();
    ui.global::<CalendarEditorForm>()
        .on_select_category(move |category| {
            selected.borrow_mut().push(category.to_string());
        });
    settle();
    reveal(&ui, "Choose an existing category");
    click(&ui, "Choose an existing category");
    key(&ui, Key::End.into());
    key(&ui, Key::Return.into());
    assert_eq!(selected_categories.borrow().as_slice(), ["Personal"]);
    assert_eq!(
        ui.global::<CalendarEditorForm>().get_categories(),
        "Work; Planning",
        "suggesting does not reorder typed categories"
    );
    render(&window, "extras-category-suggestions");

    let reminder_units = Rc::new(RefCell::new(Vec::new()));
    let units = reminder_units.clone();
    let weak = ui.as_weak();
    ui.global::<CalendarEditorForm>().on_add_reminder(move || {
        let ui = weak.upgrade().unwrap();
        units.borrow_mut().push((
            ui.global::<CalendarEditorForm>()
                .get_custom_reminder()
                .to_string(),
            ui.global::<CalendarEditorForm>().get_reminder_unit(),
        ));
    });
    reveal(&ui, "Custom reminder amount");
    enter(&ui, "Custom reminder amount", "2");
    reveal(&ui, "Reminder unit");
    click(&ui, "Reminder unit");
    key(&ui, Key::End.into());
    key(&ui, Key::Return.into());
    reveal(&ui, "Add reminder");
    click(&ui, "Add reminder");
    assert_eq!(reminder_units.borrow().as_slice(), [("2".into(), 3)]);
    render(&window, "extras-reminder-weeks");
    ui.global::<CalendarEditorForm>()
        .set_custom_reminder("".into());
    ui.global::<CalendarEditorForm>().set_repeat_index(0);
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(660., 150.),
        delta_x: 0.,
        delta_y: -3000.,
    });
    render(&window, "extras-description");
    let formats = Rc::new(RefCell::new(Vec::new()));
    let recorded = formats.clone();
    ui.global::<CalendarDescription>().on_format(move |kind| {
        recorded.borrow_mut().push(kind.to_string());
    });
    click(&ui, "Bold · Ctrl+B");
    assert_eq!(formats.borrow().last().map(String::as_str), Some("bold"));
    assert!(
        labelled(&ui, "Insert").is_none(),
        "calendar opts out without changing the mail toolbar default"
    );
    // The font, the text size, paragraph styles and inline code stay out too,
    // so the tools fit.
    for tool in ["Font", "Text size", "Paragraph style", "Inline code"] {
        assert!(find_label(&ui, tool, false).is_none(), "{tool}");
    }
    reveal(&ui, "Text color");
    click(&ui, "Text color");
    assert!(
        popup_open(&ui),
        "the shared color picker opens above the event scrim"
    );
    render(&window, "extras-shared-color-picker");
    click(&ui, "Blue");
    assert_eq!(
        formats.borrow().last().map(String::as_str),
        Some("color:#0000ff")
    );
    assert!(!popup_open(&ui));
    reveal(&ui, "Highlight");
    click(&ui, "Highlight");
    click(&ui, "Yellow");
    assert_eq!(
        formats.borrow().last().map(String::as_str),
        Some("highlight:#ffff00")
    );
    ui.global::<CalendarDescription>().set_text("Agenda".into());
    ui.global::<CalendarDescription>().set_anchor(0);
    ui.global::<CalendarDescription>().set_cursor(6);
    settle();
    reveal(&ui, "Add or edit link · Ctrl+K");
    click(&ui, "Add or edit link · Ctrl+K");
    assert!(ui.global::<CalendarDescription>().get_link_editor_open());
    render(&window, "extras-shared-link-dialog");
    let links = Rc::new(RefCell::new(Vec::new()));
    let recorded = links.clone();
    ui.global::<CalendarDescription>()
        .on_apply_link(move |url, anchor, cursor| {
            recorded
                .borrow_mut()
                .push((url.to_string(), anchor, cursor));
        });
    enter(&ui, "Link address", "https://example.com/agenda");
    assert_eq!(
        links.borrow().as_slice(),
        [("https://example.com/agenda".into(), 0, 6)]
    );
    assert!(!ui.global::<CalendarDescription>().get_link_editor_open());
    assert!(labelled(&ui, "Event description").is_some());
    // The keys the toolbar's lists and quotes have in a message.
    click(&ui, "Event description");
    for (digit, kind) in [("7", "number"), ("8", "bullet"), ("9", "quote")] {
        let shift: SharedString = Key::Shift.into();
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: shift.clone(),
        });
        with_modifier(&ui, Key::Control, digit.into());
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: shift });
        assert_eq!(formats.borrow().last().map(String::as_str), Some(kind));
    }
    // The opt-in palette bounds also work for the compact toolbar at the
    // bottom of a phone's scrolling form, in both themes.
    ui.window().set_size(slint::PhysicalSize::new(390, 844));
    ui.set_compact(true);
    for dark in [false, true] {
        ui.set_dark(dark);
        settle();
        reveal(&ui, "Text color");
        click(&ui, "Text color");
        assert!(popup_open(&ui));
        render(
            &window,
            if dark {
                "phone-shared-color-dark"
            } else {
                "phone-shared-color-light"
            },
        );
        click(&ui, "Blue");
        assert_eq!(
            formats.borrow().last().map(String::as_str),
            Some("color:#0000ff")
        );
    }
    ui.window().set_size(slint::PhysicalSize::new(1320, 1000));
    ui.set_compact(false);
    ui.set_dark(false);
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(660., 150.),
        delta_x: 0.,
        delta_y: 3000.,
    });
    render(&window, "extras-after-scroll");
    ui.set_editing(false);

    // Actions stay reachable when the keyboard leaves little height.
    click(&ui, "Event title");
    ui.set_compact(true);
    ui.window().set_size(slint::PhysicalSize::new(390, 400));
    for dark in [false, true] {
        ui.set_dark(dark);
        render(
            &window,
            if dark {
                "phone-short-dark"
            } else {
                "phone-short-light"
            },
        );
        let title = labelled(&ui, "Event title").unwrap();
        let rect = title.geometry();
        let text_right = title.map_to_window(rect.origin).x + rect.size.width;
        assert!(text_right <= 355.);
        let mut ancestor = title.parent_item(ParentItemTraversalMode::StopAtPopups);
        let mut scroll_right = None;
        while let Some(item) = ancestor {
            if item.downcast::<Flickable>().is_some() {
                let rect = item.geometry();
                scroll_right = Some(item.map_to_window(rect.origin).x + rect.size.width);
                break;
            }
            ancestor = item.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        // The text's 12px inset plus a separate scrollbar gutter.
        assert!(scroll_right.unwrap() - text_right >= 28.);
    }
    click(&ui, "Cancel");
    assert!(!ui.get_open());

    // An edit that changes nothing closes without saving.
    ui.set_dark(false);
    ui.window().set_size(slint::PhysicalSize::new(390, 844));
    show_times(
        &ui,
        &timing,
        ("2026-12-10", 9 * 60),
        ("2026-12-10", 10 * 60),
        false,
    );
    let unchanged = Rc::new(Cell::new(true));
    let answer = unchanged.clone();
    ui.global::<CalendarEditorForm>()
        .on_unchanged(move || answer.get());
    let reopen = || {
        ui.set_open(true);
        settle();
    };
    ui.set_editing(true);
    reopen();
    let count = saved.borrow().len();
    click(&ui, "Save");
    assert!(!ui.get_open());
    assert_eq!(saved.borrow().len(), count);
    unchanged.set(false);
    reopen();
    click(&ui, "Save");
    assert_eq!(saved.borrow().len(), count + 1);
    // Back closes the editor too, and asks first only after a change. It
    // closes what is open over the editor before the editor itself.
    let back = || {
        let form = ui.global::<CalendarEditorForm>();
        form.set_back_presses(form.get_back_presses() + 1);
        settle();
    };
    let asking = || labelled(&ui, "Discard changes").is_some();
    back();
    assert!(asking());
    back();
    assert!(!asking() && ui.get_open());
    unchanged.set(true);
    back();
    assert!(!ui.get_open());
    unchanged.set(false);
    reopen();
    ui.global::<CalendarDescription>()
        .set_link_editor_open(true);
    settle();
    back();
    assert!(!ui.global::<CalendarDescription>().get_link_editor_open());
    assert!(!asking() && ui.get_open());
    ui.set_repeats(true);
    click(&ui, "Save");
    assert!(labelled(&ui, "This event").is_some());
    back();
    assert!(labelled(&ui, "This event").is_none() && ui.get_open());
    ui.set_repeats(false);
    // Text being typed that isn't a date is a change too.
    unchanged.set(true);
    reveal(&ui, "Start date");
    type_over(&ui, "Start date", "Someday");
    back();
    assert!(asking());
    click(&ui, "Keep editing");
    enter(&ui, "Start date", "Dec 10");
    // A desktop's backdrop closes the editor as Back does.
    ui.set_compact(false);
    ui.window().set_size(slint::PhysicalSize::new(1320, 1000));
    settle();
    let backdrop = || {
        let position = slint::LogicalPosition::new(20., 20.);
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
        settle();
    };
    backdrop();
    assert!(!ui.get_open());
    unchanged.set(false);
    reopen();
    backdrop();
    assert!(asking());
    click(&ui, "Discard changes");
    assert!(!ui.get_open());
    assert_eq!(saved.borrow().len(), count + 1);
    ui.hide().unwrap();
}
