//! Render and drive the production start/end editor without an account or display.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::Flickable;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel, SharedString};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};
#[path = "../src/calendar_editor.rs"]
mod editor_timing;
use chrono::{Datelike, NaiveDate, NaiveTime};
use editor_timing::EditorTiming;

slint::slint! {
    #[edition = "1.19"]
    import { Palette } from "std-widgets.slint";
    import { CalendarEventDialog } from "../ui/dialogs/calendar-event-dialog.slint";
    export { CalendarEditorCalendars, CalendarEditorTarget, CalendarEditorPickers } from "../ui/dialogs/calendar-event-dialog.slint";
    export { CalendarEditorForm } from "../ui/components/calendar-editor-extras.slint";
    export { CalendarDescription } from "../ui/components/calendar-description.slint";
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
        in-out property <bool> all-day;
        in-out property <bool> keep-duration: true;
        in-out property <string> event-title: "Planning session";
        in-out property <string> location;
        in-out property <string> start-date: "2026-12-10";
        in-out property <string> start-time: "09:00";
        in-out property <string> end-date: "2026-12-10";
        in-out property <string> end-time: "10:00";
        callback saved(string, string, string, string, string, int, bool);
        callback start-changed;
        callback end-changed;
        callback mode-changed;
        callback lock-changed;
        init => { Palette.color-scheme = ColorScheme.light; }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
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
            surface: AppTheme.surface;
            title-color: AppTheme.heading;
            calendar_editor_open <=> root.open;
            calendar_event_editing: root.editing;
            calendar_event_title <=> root.event-title;
            calendar_event_location <=> root.location;
            calendar_event_date <=> root.start-date;
            calendar_event_time <=> root.start-time;
            calendar_event_end_date <=> root.end-date;
            calendar_event_end_time <=> root.end-time;
            calendar_event_repeats: root.repeats;
            calendar_event_opened_date: "2026-12-10";
            calendar_event_all_day <=> root.all-day;
            calendar_event_keep_duration <=> root.keep-duration;
            calendar-editor-start-changed => { root.start-changed(); }
            calendar-editor-end-changed => { root.end-changed(); }
            calendar-editor-mode-changed => { root.mode-changed(); }
            calendar-editor-lock-changed => { root.lock-changed(); }
            calendar-save-event(title, date, time, end-date, end-time, color, series) => {
                root.saved(title, date, time, end-date, end-time, color, series);
            }
        }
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

fn labelled(ui: &CalendarEditorHarness, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    let find = |root: ItemRc| {
        root.visit_descendants(|item| {
            if item.is_visible()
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
}

fn key(ui: &CalendarEditorHarness, text: SharedString) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn replace(ui: &CalendarEditorHarness, label: &str, value: &str) {
    click(ui, label);
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    key(ui, "a".into());
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    key(ui, value.into());
}

#[derive(Debug, PartialEq)]
struct Saved {
    title: String,
    start_date: String,
    start_time: String,
    end_date: String,
    end_time: String,
    series: bool,
}

#[test]
fn editor_submits_both_endpoints_and_preserves_series_scope_and_all_day_dates() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditorHarness::new().unwrap();
    ui.global::<CalendarEditorCalendars>()
        .set_labels(slint::ModelRc::new(slint::VecModel::from(vec![
            "Team · owner@calendar.example".into(),
            "On this device only".into(),
        ])));
    ui.global::<CalendarEditorCalendars>()
        .set_targets(slint::ModelRc::new(slint::VecModel::from(vec![
            CalendarEditorTarget {
                calendar_id: "8".into(),
                account_id: "2".into(),
                label: "Team · owner@calendar.example".into(),
                local: false,
                provider: "generic".into(),
            },
            CalendarEditorTarget {
                account_id: "0".into(),
                label: "On this device only".into(),
                local: true,
                ..Default::default()
            },
        ])));
    ui.global::<CalendarEditorPickers>()
        .on_date_part(|text, part| {
            let date = NaiveDate::parse_from_str(&text, "%Y-%m-%d")
                .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 12, 10).unwrap());
            match part {
                0 => date.year(),
                1 => date.month() as i32,
                _ => date.day() as i32,
            }
        });
    ui.global::<CalendarEditorPickers>()
        .on_date_text(|year, month, day| {
            NaiveDate::from_ymd_opt(year, month as u32, day as u32)
                .unwrap()
                .format("%Y-%m-%d")
                .to_string()
                .into()
        });
    ui.global::<CalendarEditorPickers>()
        .on_time_part(|text, part| {
            let (hour, minute) = text.split_once(':').unwrap_or(("9", "0"));
            if part == 0 {
                hour.parse().unwrap_or(9)
            } else {
                minute.parse().unwrap_or(0)
            }
        });
    ui.global::<CalendarEditorPickers>()
        .on_time_text(|hour, minute| format!("{hour:02}:{minute:02}").into());
    ui.global::<MotionSettings>().set_enabled(false);
    let saved = Rc::new(RefCell::new(Vec::new()));
    let result = saved.clone();
    let timing = Rc::new(RefCell::new(EditorTiming::default()));
    let timing_for_start = timing.clone();
    let weak = ui.as_weak();
    ui.on_start_changed(move || {
        let ui = weak.upgrade().unwrap();
        let Ok(date) = NaiveDate::parse_from_str(&ui.get_start_date(), "%Y-%m-%d") else {
            return;
        };
        let time = if ui.get_all_day() {
            NaiveTime::MIN
        } else {
            let Ok(time) = NaiveTime::parse_from_str(&ui.get_start_time(), "%H:%M") else {
                return;
            };
            time
        };
        if let Some(end) = timing_for_start.borrow().followed_end(date.and_time(time)) {
            ui.set_end_date(end.date().format("%Y-%m-%d").to_string().into());
            if !ui.get_all_day() {
                ui.set_end_time(end.time().format("%H:%M").to_string().into());
            }
        }
    });
    let timing_for_end = timing.clone();
    let weak = ui.as_weak();
    ui.on_end_changed(move || {
        timing_for_end.borrow_mut().edit_end();
        weak.upgrade().unwrap().set_keep_duration(false);
    });
    let timing_for_mode = timing.clone();
    let weak = ui.as_weak();
    ui.on_mode_changed(move || {
        let ui = weak.upgrade().unwrap();
        let endpoint = |date: SharedString, time: SharedString| {
            let date = NaiveDate::parse_from_str(&date, "%Y-%m-%d").unwrap();
            let time = if ui.get_all_day() {
                NaiveTime::MIN
            } else {
                NaiveTime::parse_from_str(&time, "%H:%M").unwrap()
            };
            date.and_time(time)
        };
        timing_for_mode
            .borrow_mut()
            .set_all_day(
                ui.get_all_day(),
                endpoint(ui.get_start_date(), ui.get_start_time()),
                endpoint(ui.get_end_date(), ui.get_end_time()),
            )
            .unwrap();
    });
    let timing_for_lock = timing.clone();
    let weak = ui.as_weak();
    ui.on_lock_changed(move || {
        let ui = weak.upgrade().unwrap();
        let endpoint = |date: SharedString, time: SharedString| {
            NaiveDate::parse_from_str(&date, "%Y-%m-%d")
                .unwrap()
                .and_time(if ui.get_all_day() {
                    NaiveTime::MIN
                } else {
                    NaiveTime::parse_from_str(&time, "%H:%M").unwrap()
                })
        };
        timing_for_lock
            .borrow_mut()
            .set_locked(
                ui.get_keep_duration(),
                endpoint(ui.get_start_date(), ui.get_start_time()),
                endpoint(ui.get_end_date(), ui.get_end_time()),
            )
            .unwrap();
    });
    ui.on_saved(
        move |title, start_date, start_time, end_date, end_time, _, series| {
            result.borrow_mut().push(Saved {
                title: title.to_string(),
                start_date: start_date.to_string(),
                start_time: start_time.to_string(),
                end_date: end_date.to_string(),
                end_time: end_time.to_string(),
                series,
            });
        },
    );
    ui.show().unwrap();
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
                assert!(labelled(&ui, label).is_some());
            }
            if compact {
                let title = labelled(&ui, "Event title").unwrap();
                assert!(title.map_to_window(title.geometry().origin).y < 128.);
            }
            click(&ui, "Create");
            let saved = saved.borrow();
            let last = saved.last().unwrap();
            assert_eq!(last.start_date, "2026-12-10");
            assert_eq!(last.start_time, "09:00");
            assert_eq!(last.end_date, "2026-12-10");
            assert_eq!(last.end_time, "10:00");
        }
    }
    ui.window().set_size(slint::PhysicalSize::new(1320, 1000));
    ui.set_compact(false);
    ui.set_dark(false);
    render(&window, "calendar-before-selection");
    click(&ui, "Calendar");
    render(&window, "calendar-selection");
    key(&ui, Key::End.into());
    key(&ui, Key::Return.into());
    assert_eq!(
        ui.global::<CalendarEditorCalendars>().get_current_index(),
        1
    );
    assert!(ui.global::<CalendarEditorCalendars>().get_local());
    render(&window, "local-calendar");
    click(&ui, "Calendar");
    key(&ui, Key::Home.into());
    key(&ui, Key::Return.into());
    assert_eq!(
        ui.global::<CalendarEditorCalendars>().get_current_index(),
        0
    );
    assert!(!ui.global::<CalendarEditorCalendars>().get_local());
    replace(&ui, "Location", "Room 2");
    assert_eq!(ui.get_location(), "Room 2");

    click(&ui, "Choose start date");
    render(&window, "date-picker-light");
    click(&ui, "11");
    click(&ui, "OK");
    assert_eq!(ui.get_start_date(), "2026-12-11");
    assert_eq!(ui.get_end_date(), "2026-12-11");
    render(&window, "date-selected");
    click(&ui, "Choose end date");
    render(&window, "date-picker-cancel");
    click(&ui, "12");
    click(&ui, "Cancel");
    assert_eq!(ui.get_end_date(), "2026-12-11");
    render(&window, "date-picker-cancelled");

    click(&ui, "Choose start time");
    render(&window, "time-picker-light");
    click(&ui, "Toggle input picker");
    render(&window, "time-picker-input");
    replace(&ui, "hour", "11");
    replace(&ui, "minute", "30");
    click(&ui, "OK");
    assert_eq!(ui.get_start_time(), "11:30");
    assert_eq!(ui.get_end_time(), "12:30");
    ui.set_dark(true);
    render(&window, "time-selected-dark");
    click(&ui, "Choose end time");
    render(&window, "time-picker-dark");
    click(&ui, "Cancel");
    assert_eq!(ui.get_end_time(), "12:30");
    render(&window, "time-picker-cancelled");
    click(&ui, "Keep duration when changing the start");
    assert!(!ui.get_keep_duration());
    replace(&ui, "Start time", "10:30");
    assert_eq!(ui.get_end_time(), "12:30");
    click(&ui, "Keep duration when changing the start");
    assert!(ui.get_keep_duration());
    replace(&ui, "Start time", "09:30");
    assert_eq!(ui.get_end_time(), "11:30");
    click(&ui, "All day");
    render(&window, "all-day-toggled-on");
    assert!(ui.get_all_day());
    assert!(labelled(&ui, "Start time").is_none());
    let (start, end) = timing
        .borrow()
        .new_event_times(
            NaiveDate::from_ymd_opt(2026, 12, 11)
                .unwrap()
                .and_time(NaiveTime::MIN),
            NaiveDate::from_ymd_opt(2026, 12, 11)
                .unwrap()
                .and_time(NaiveTime::MIN),
        )
        .unwrap();
    assert_eq!(end - start, 86_400_000);
    replace(&ui, "Start date", "2026-12-12");
    assert_eq!(ui.get_end_date(), "2026-12-12");
    assert_eq!(ui.get_start_time(), "09:30");
    assert_eq!(ui.get_end_time(), "11:30");
    click(&ui, "All day");
    render(&window, "all-day-toggled-off");
    assert!(!ui.get_all_day());
    assert_eq!(ui.get_start_time(), "09:30");
    assert_eq!(ui.get_end_time(), "11:30");
    assert!(labelled(&ui, "End time").is_some());

    for editing in [false, true] {
        ui.window().set_size(slint::PhysicalSize::new(1320, 1000));
        ui.set_compact(false);
        render(&window, "desktop-before-typing");
        ui.set_editing(editing);
        timing.replace(EditorTiming::default());
        ui.set_keep_duration(true);
        ui.set_start_date("2026-12-08".into()); // Tuesday
        ui.set_start_time("09:00".into());
        ui.set_end_date("2026-12-08".into());
        ui.set_end_time("10:00".into());
        replace(&ui, "Start date", "2026-12-07"); // Monday
        assert_eq!(ui.get_end_date(), "2026-12-07");
        assert_eq!(ui.get_end_time(), "10:00");
        replace(&ui, "Start date", "2026-12-09"); // Wednesday
        assert_eq!(ui.get_end_date(), "2026-12-09");
        replace(&ui, "Start time", "09:30");
        assert_eq!(ui.get_end_time(), "10:30");
        replace(&ui, "Start time", "not a time");
        assert_eq!(ui.get_end_time(), "10:30");
        replace(&ui, "Start time", "23:30");
        assert_eq!(ui.get_end_date(), "2026-12-10");
        assert_eq!(ui.get_end_time(), "00:30");
        let start = NaiveDate::from_ymd_opt(2026, 12, 9)
            .unwrap()
            .and_hms_opt(23, 30, 0)
            .unwrap();
        let end = timing.borrow().followed_end(start).unwrap();
        let (start_ms, end_ms) = timing.borrow().new_event_times(start, end).unwrap();
        assert_eq!(end_ms - start_ms, 3_600_000);
        replace(&ui, "End time", "01:15");
        assert!(timing.borrow().end_edited());
        replace(&ui, "Start time", "22:00");
        assert_eq!(ui.get_end_date(), "2026-12-10");
        assert_eq!(ui.get_end_time(), "01:15");
        render(
            &window,
            if editing {
                "moved-existing"
            } else {
                "moved-new"
            },
        );
        click(&ui, if editing { "Save" } else { "Create" });
        assert_eq!(saved.borrow().last().unwrap().end_time, "01:15");
    }
    ui.set_editing(false);
    timing.replace(EditorTiming::default());
    ui.set_keep_duration(true);
    ui.set_start_date("2026-12-10".into());
    ui.set_start_time("09:00".into());
    ui.set_end_date("2026-12-10".into());
    ui.set_end_time("10:00".into());
    ui.window().set_size(slint::PhysicalSize::new(390, 844));
    ui.set_compact(true);
    render(&window, "phone-before-overnight");
    // Both rows are editable with the keyboard, including an overnight range.
    replace(&ui, "Start time", "23:30");
    replace(&ui, "End date", "2026-12-12");
    replace(&ui, "End time", "01:15");
    render(&window, "phone-overnight");
    click(&ui, "Create");
    assert_eq!(
        saved.borrow().last().unwrap(),
        &Saved {
            title: "Planning session".into(),
            start_date: "2026-12-10".into(),
            start_time: "23:30".into(),
            end_date: "2026-12-12".into(),
            end_time: "01:15".into(),
            series: true,
        }
    );
    // Existing recurrence scope confirmation still receives both endpoints.
    ui.set_editing(true);
    ui.set_repeats(true);
    render(&window, "repeating");
    let before = saved.borrow().len();
    click(&ui, "Save");
    render(&window, "series-question");
    assert_eq!(saved.borrow().len(), before);
    click(&ui, "This event");
    assert!(!saved.borrow().last().unwrap().series);
    render(&window, "after-occurrence");
    click(&ui, "Save");
    render(&window, "series-question-again");
    click(&ui, "All events");
    assert!(saved.borrow().last().unwrap().series);
    // An occurrence moved to a different day is only saved on its own.
    ui.set_start_date("2026-12-11".into());
    render(&window, "moved-occurrence");
    click(&ui, "Save");
    assert!(!saved.borrow().last().unwrap().series);
    ui.set_repeats(false);
    // The full form uses production controls, not a second mock-up. Scrolling
    // reaches its extra fields without moving the fixed Save/Cancel actions.
    ui.window().set_size(slint::PhysicalSize::new(1320,1000));
    ui.set_compact(false);
    ui.set_all_day(false);
    ui.set_dark(false);
    render(&window,"extras-before-scroll");
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position:slint::LogicalPosition::new(660.,150.),delta_x:0.,delta_y:-350.,
    });
    render(&window,"extras-categories");
    replace(&ui,"Categories","Work; Planning");
    assert_eq!(ui.global::<CalendarEditorForm>().get_categories(),"Work; Planning");
    click(&ui,"Repeat");
    key(&ui,Key::Home.into());
    key(&ui,Key::DownArrow.into());
    key(&ui,Key::Return.into());
    assert_eq!(ui.global::<CalendarEditorForm>().get_repeat_index(),1);
    render(&window,"extras-recurrence");
    ui.global::<CalendarEditorForm>().set_repeat_index(0);
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position:slint::LogicalPosition::new(660.,150.),delta_x:0.,delta_y:-3000.,
    });
    render(&window,"extras-description");
    let formats = Rc::new(RefCell::new(Vec::new()));
    let recorded = formats.clone();
    ui.global::<CalendarDescription>().on_format(move |kind| { recorded.borrow_mut().push(kind.to_string()); });
    click(&ui,"Bold");
    assert_eq!(formats.borrow().last().map(String::as_str),Some("bold"));
    assert!(labelled(&ui,"Event description").is_some());
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position:slint::LogicalPosition::new(660.,150.),delta_x:0.,delta_y:3000.,
    });
    render(&window,"extras-after-scroll");
    ui.window().set_size(slint::PhysicalSize::new(390,844));
    ui.set_compact(true);
    ui.set_all_day(true);
    ui.set_start_date("2026-12-10".into());
    ui.set_end_date("2026-12-12".into());
    timing.replace(EditorTiming::new(Some(3 * 86_400_000), true));
    render(&window, "all-day-before-move");
    replace(&ui, "Start date", "2026-12-09");
    assert_eq!(ui.get_end_date(), "2026-12-11");
    replace(&ui, "End date", "2026-12-12");
    replace(&ui, "Start date", "2026-12-08");
    assert_eq!(ui.get_end_date(), "2026-12-12");
    for dark in [false, true] {
        ui.set_dark(dark);
        render(
            &window,
            &format!("all-day-{}", if dark { "dark" } else { "light" }),
        );
        assert!(labelled(&ui, "Start time").is_none());
        assert!(labelled(&ui, "End time").is_none());
        assert!(labelled(&ui, "Start date").is_some());
        assert!(labelled(&ui, "End date").is_some());
    }
    // Actions remain reachable when the keyboard reduces the available height.
    // Keep the title in view for the gutter measurement below; the previous
    // edit otherwise scrolls the focused start date into view after resizing.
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
        // The text's 12px inset plus a separate scrollbar gutter. The old
        // layout left only 16px here, drawing the bar over the field border.
        assert!(scroll_right.unwrap() - text_right >= 28.);
    }
    click(&ui, "Save");
    click(&ui, "Cancel");
    assert!(!ui.get_open());
    ui.hide().unwrap();
}
