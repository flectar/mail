//! Drive the production calendar grids, event details and view tabs without
//! a display or a real account.
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, accessible_descendents,
    accessible_focus_delegate_position, nearest_accessible_item,
};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    import { CalendarBar, CalendarDay, CalendarEventRow, CalendarTimedBlock, CalendarWeekDay } from "../ui/models.slint";
    import { FunctionalCalendarView } from "../ui/components/calendar.slint";
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings, UiDirection } from "../ui/design-system.slint";
    export { DateTimeFields } from "../ui/components/date-time-fields.slint";
    export component CalendarEditHarness inherits Window {
        preferred-width: 800px;
        preferred-height: 720px;
        in property <CalendarEventRow> event;
        in property <[CalendarDay]> days;
        in property <[CalendarWeekDay]> week;
        in property <[CalendarBar]> bars;
        in property <[CalendarTimedBlock]> blocks;
        in-out property <string> selected;
        in-out property <int> refreshes;
        in property <int> reveal;
        in property <bool> compact: false;
        in-out property <string> view-mode: "week";
        in-out property <bool> dark: false;
        callback edited(int);
        callback deleted(int);
        init => { Palette.color-scheme = ColorScheme.light; }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        FunctionalCalendarView {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            view-mode: root.view-mode;
            set-view(mode) => { root.view-mode = mode; }
            sidebar-collapsed: true;
            month-days: root.days;
            week-days: root.week;
            month-bars: root.bars;
            month-row-lanes: [root.bars.length, 0, 0, 0, 0, 0];
            week-bars: root.bars;
            week-lanes: root.bars.length;
            timed-blocks: root.blocks;
            select-date(iso) => { root.selected = iso; }
            refresh => { root.refreshes += 1; }
            reveal-event: root.event;
            reveal-request: root.reveal;
            month-title: "December 2026";
            background-color: AppTheme.surface;
            sidebar-color: AppTheme.sidebar-bg;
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
            edit-event(id) => { root.edited(id); }
            delete-event(id) => { root.deleted(id); }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn render(window: &Rc<MinimalSoftwareWindow>, name: &str) {
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    let drawn = window.draw_if_needed(|renderer| {
        let size = window.size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        renderer.render(&mut pixels, size.width as usize);
        if let Some(directory) = std::env::var_os("FLECTAR_CALENDAR_EDIT_SCREENSHOT_DIR") {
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
    });
    assert!(drawn);
}

fn click(ui: &CalendarEditHarness, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

fn press(ui: &CalendarEditHarness, key: Key) {
    let text = slint::SharedString::from(key);
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn event_details_offer_the_actions_the_event_allows() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(800, 720));
    ui.global::<MotionSettings>().set_enabled(false);
    let edited = Rc::new(Cell::new(0));
    let result = edited.clone();
    ui.on_edited(move |id| result.set(id));
    let deleted = Rc::new(Cell::new(0));
    let result = deleted.clone();
    ui.on_deleted(move |id| result.set(id));
    ui.show().unwrap();

    let mut event = CalendarEventRow {
        id: 42,
        editable: true,
        title: "Appointment from another client".into(),
        source: "provider".into(),
        provider: "generic".into(),
        calendar: "Personal (CalDAV)".into(),
        account: "owner@calendar.example".into(),
        date_label: "10 December 2026".into(),
        detail: "09:00 – 10:00".into(),
        ..Default::default()
    };
    for (dark, name) in [(false, "synced-light"), (true, "synced-dark")] {
        ui.set_dark(dark);
        ui.set_event(event.clone());
        ui.set_reveal(ui.get_reveal() + 1);
        render(&window, name);
        edited.set(0);
        // A synced event must not acquire the local-only Delete action.
        // If it did, this click would open a confirmation over Edit.
        click(&ui, 210., 648.);
        click(&ui, 500., 648.);
        assert_eq!(edited.get(), 42);
        assert_eq!(deleted.get(), 0);
    }
    event.editable = false;
    ui.set_event(event.clone());
    ui.set_reveal(ui.get_reveal() + 1);
    render(&window, "read-only");
    edited.set(0);
    click(&ui, 210., 648.);
    click(&ui, 500., 648.);
    assert_eq!(edited.get(), 0);
    assert_eq!(deleted.get(), 0);

    // One made here offers Delete too, which asks first.
    event.editable = true;
    event.deletable = true;
    event.source = "local".into();
    ui.set_event(event);
    ui.set_reveal(ui.get_reveal() + 1);
    render(&window, "local");
    click(&ui, 210., 648.);
    render(&window, "local-delete");
    // The question covers Edit.
    click(&ui, 500., 648.);
    assert_eq!(edited.get(), 0);
    assert_eq!(deleted.get(), 0);
    // Tab moves from Keep event to Delete event.
    press(&ui, Key::Tab);
    press(&ui, Key::Return);
    render(&window, "local-deleted");
    assert_eq!(deleted.get(), 42);
    ui.hide().unwrap();
}

/// The labels of the shown elements with `role`, in tree order. Assistive
/// technology is told that the others are hidden.
fn shown_with_role(ui: &CalendarEditHarness, role: AccessibleRole) -> Vec<String> {
    let inner = WindowInner::from_pub(ui.window());
    let mut labels = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.accessible_role() == role && item.is_visible() {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            labels.push(label.unwrap_or_default().to_string());
        }
        ControlFlow::<()>::Continue(())
    });
    labels
}

fn control(ui: &CalendarEditHarness, role: AccessibleRole, label: &str) -> ItemRc {
    let inner = WindowInner::from_pub(ui.window());
    let find = |root: ItemRc| {
        root.visit_descendants(|item| {
            if item.accessible_role() == role
                && item.is_visible()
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
            return item;
        }
    }
    find(ItemRc::new_root(inner.component()))
        .unwrap_or_else(|| panic!("no shown control {label:?}"))
}

fn tab(ui: &CalendarEditHarness, label: &str) -> ItemRc {
    control(ui, AccessibleRole::Tab, label)
}

// Inspect the tab list exposed to assistive technology independently of
// the coordinates and the traversal order of the visual items.
fn assert_tab_focus(ui: &CalendarEditHarness, labels: &[&str], current: usize) {
    let inner = WindowInner::from_pub(ui.window());
    let list = nearest_accessible_item(inner.focus_item.borrow().upgrade().unwrap());
    assert_eq!(list.accessible_role(), AccessibleRole::TabList);
    let tabs: Vec<_> = accessible_descendents(&list).collect();
    assert_eq!(tabs.len(), labels.len());
    for (i, item) in tabs.iter().enumerate() {
        assert_eq!(item.accessible_role(), AccessibleRole::Tab);
        assert_eq!(
            item.accessible_string_property(AccessibleStringProperty::Label)
                .as_deref(),
            Some(labels[i])
        );
        assert_eq!(
            item.accessible_string_property(AccessibleStringProperty::ItemSelected)
                .as_deref(),
            Some(if i == current { "true" } else { "false" })
        );
    }
    assert_eq!(accessible_focus_delegate_position(&list), Some(current));
    assert_eq!(
        shown_with_role(ui, AccessibleRole::TabPanel),
        [labels[current]]
    );
}

fn drag(ui: &CalendarEditHarness, from: LogicalPosition, to: LogicalPosition) {
    let button = PointerEventButton::Left;
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: from,
        button,
    });
    // In steps, as a pull counts from where it took over.
    for step in 1..=10 {
        let part = step as f32 / 10.;
        let position = LogicalPosition::new(
            from.x + (to.x - from.x) * part,
            from.y + (to.y - from.y) * part,
        );
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
    }
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: to,
        button,
    });
}

#[test]
fn days_spans_and_pointer_targets_change_direction_together() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.global::<DateTimeFields>().set_first_weekday(6);
    // Sunday, December 6 through Saturday, December 19.
    let iso = |day: i32| slint::SharedString::from(format!("2026-12-{day:02}"));
    let event = |name: &str| CalendarEventRow {
        title: name.into(),
        ..Default::default()
    };
    // Tuesday has four all-day events. Only two rows fit above "more".
    let bar = |name: &str, column, span, lane| CalendarBar {
        event: event(name),
        column,
        span,
        lane,
        ..Default::default()
    };
    let bars = vec![
        bar("Retreat", 1, 3, 0),
        bar("Workshop", 2, 1, 1),
        bar("Briefing", 2, 1, 2),
        bar("Training", 2, 1, 3),
    ];
    let mut days = Vec::new();
    let mut week = Vec::new();
    for day in 6..=19 {
        let rows: Vec<_> = bars
            .iter()
            .filter(|bar| (bar.column..bar.column + bar.span).contains(&(day - 6)))
            .map(|bar| bar.event.clone())
            .collect();
        let count = rows.len() as i32;
        let events = ModelRc::new(VecModel::from(rows));
        let more_from = ModelRc::from([0, 1, 2, 3, 4].map(|lane| (count - lane).max(0)));
        if day <= 12 {
            week.push(CalendarWeekDay {
                iso_date: iso(day),
                date_label: iso(day),
                day: day.to_string().into(),
                events: events.clone(),
                more_from: more_from.clone(),
                ..Default::default()
            });
        }
        days.push(CalendarDay {
            iso_date: iso(day),
            date_label: iso(day),
            day: day.to_string().into(),
            events,
            more_from,
            ..Default::default()
        });
    }
    ui.set_days(ModelRc::new(VecModel::from(days)));
    ui.set_week(ModelRc::new(VecModel::from(week)));
    ui.set_bars(ModelRc::new(VecModel::from(bars)));
    let block = |lane, name: &str| CalendarTimedBlock {
        event: event(name),
        column: 2,
        start_minutes: 540,
        end_minutes: 600,
        lane,
        lanes: 2,
        lane_span: 1,
        ..Default::default()
    };
    ui.set_blocks(ModelRc::from([block(0, "First"), block(1, "Second")]));
    ui.show().unwrap();

    let bounds = |label: &str| {
        let item = control(&ui, AccessibleRole::Button, label);
        let rect = item.geometry();
        let origin = item.map_to_native_window(rect.origin);
        (origin.x, origin.y, rect.size.width, rect.size.height)
    };
    let activate = |label: &str| {
        let (x, y, w, h) = bounds(label);
        click(&ui, x + w / 2., y + h / 2.);
    };
    let day = |n| {
        let (x, y, w, _) = bounds(&format!("Select {}", iso(n)));
        LogicalPosition::new(x + w / 2., y + 12.)
    };
    let mut time_bounds = None;
    for (mode, compact) in [("week", false), ("month", false), ("month", true)] {
        ui.set_view_mode(mode.into());
        ui.set_compact(compact);
        ui.window().set_size(slint::PhysicalSize::new(
            if compact { 390 } else { 980 },
            800,
        ));
        for rtl in [false, true] {
            ui.global::<UiDirection>().set_rtl(rtl);
            render(&window, &format!("grid-{mode}-{compact}-{rtl}"));
            assert_eq!(day(6).x > day(12).x, rtl);
            let first = day(6);
            click(&ui, first.x, first.y);
            assert_eq!(ui.get_selected(), iso(6));
            // A press that leaves its day chooses none. Down on a phone, it
            // pulls the month and checks the calendars.
            drag(&ui, day(if mode == "week" { 11 } else { 16 }), day(7));
            assert_eq!(ui.get_refreshes(), 0);
            let from = day(9);
            drag(&ui, from, LogicalPosition::new(from.x, from.y + 180.));
            assert_eq!(ui.get_refreshes(), i32::from(compact));
            assert_eq!(ui.get_selected(), iso(6));
            ui.set_refreshes(0);
            if !compact {
                let (x, _, width, _) = bounds("View details for Retreat");
                for n in 6..=12 {
                    assert_eq!((x..x + width).contains(&day(n).x), (7..=9).contains(&n));
                }
            }
            if mode == "week" {
                let (a, y, w, h) = bounds("View details for First");
                let (b, y2, w2, h2) = bounds("View details for Second");
                assert_eq!(a > b, rtl);
                assert_eq!((y, h), (y2, h2));
                let (left, _, width, _) = bounds("Select 2026-12-08");
                assert!(a.min(b) >= left && (a + w).max(b + w2) <= left + width);
                assert_eq!(*time_bounds.get_or_insert((y, h)), (y, h));

                activate("Show all events on 2026-12-08");
                render(&window, &format!("more-{rtl}"));
                activate("View details for Briefing");
                render(&window, &format!("details-{rtl}"));
                assert!(
                    WindowInner::from_pub(ui.window())
                        .active_popups()
                        .is_empty()
                );
                control(&ui, AccessibleRole::Button, "Close calendar details");
                activate("Close");
            }
        }
    }
    ui.hide().unwrap();
}

/// The week view shows when an event is as long as one line of it fits.
#[test]
fn an_event_shows_its_time_on_as_many_lines_as_fit() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.set_week(ModelRc::new(VecModel::from(vec![
        CalendarWeekDay::default();
        7
    ])));
    let block = |lane, detail: &str, end_minutes| CalendarTimedBlock {
        event: CalendarEventRow {
            title: "Review".into(),
            detail: detail.into(),
            ..Default::default()
        },
        column: 2,
        start_minutes: 540,
        end_minutes,
        lane,
        lanes: 2,
        lane_span: 1,
        ..Default::default()
    };
    let (hour, half) = ("9:00 AM – 10:00 AM", "9:00 AM – 9:30 AM");
    ui.set_blocks(ModelRc::from([block(0, hour, 600), block(1, half, 570)]));
    ui.show().unwrap();
    // An hour is about 45, 55 and 85 px high. Two lines fit the last.
    for (height, name) in [(620, "small"), (720, "one-line"), (1020, "two-lines")] {
        ui.window().set_size(slint::PhysicalSize::new(900, height));
        render(&window, &format!("event-time-{name}"));
        let texts = shown_with_role(&ui, AccessibleRole::Text);
        assert!(texts.iter().any(|text| text == hour), "{name}: {texts:?}");
        assert!(!texts.iter().any(|text| text == half), "{name}: {texts:?}");
    }
    ui.hide().unwrap();
}

/// The view tabs on desktops and phones are named, and what they show is
/// the chosen tab's panel, named as that tab.
#[test]
fn view_tabs_name_their_list_and_the_panel_they_show() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(800, 720));
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    render(&window, "view-tabs-week");

    assert_eq!(shown_with_role(&ui, AccessibleRole::TabList), ["Calendar"]);
    assert_eq!(
        shown_with_role(&ui, AccessibleRole::Tab),
        ["Week", "Month", "Agenda"]
    );
    assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), ["Week"]);
    for (label, mode) in [("Month", "month"), ("Agenda", "agenda"), ("Week", "week")] {
        tab(&ui, label).accessible_action(&AccessibilityAction::Default);
        render(&window, &format!("view-tabs-{mode}"));
        assert_eq!(ui.get_view_mode(), mode);
        assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), [label]);
    }

    let labels = ["Week", "Month", "Agenda"];
    for (rtl, next, previous) in [
        (false, Key::RightArrow, Key::LeftArrow),
        (true, Key::LeftArrow, Key::RightArrow),
    ] {
        ui.global::<UiDirection>().set_rtl(rtl);
        render(&window, &format!("view-tabs-rtl-{rtl}"));
        let x = |label| {
            let item = tab(&ui, label);
            item.map_to_window(item.geometry().origin).x
        };
        assert_eq!(x("Week") > x("Month"), rtl);
        tab(&ui, "Week").accessible_action(&AccessibilityAction::Default);
        assert_tab_focus(&ui, &labels, 0);
        for (key, index) in [(next, 1), (previous, 0), (previous, 2), (Key::Home, 0)] {
            press(&ui, key);
            assert_tab_focus(&ui, &labels, index);
        }
    }

    // A phone shows the month for the week view, and has no week tab.
    ui.window().set_size(slint::PhysicalSize::new(390, 780));
    ui.set_compact(true);
    render(&window, "view-tabs-phone-month");
    assert_eq!(shown_with_role(&ui, AccessibleRole::TabList), ["Calendar"]);
    assert_eq!(
        shown_with_role(&ui, AccessibleRole::Tab),
        ["Month", "Agenda"]
    );
    assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), ["Month"]);
    tab(&ui, "Agenda").accessible_action(&AccessibilityAction::Default);
    render(&window, "view-tabs-phone-agenda");
    assert_eq!(ui.get_view_mode(), "agenda");
    assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), ["Agenda"]);
    assert_tab_focus(&ui, &["Month", "Agenda"], 1);
    press(&ui, Key::RightArrow);
    assert_tab_focus(&ui, &["Month", "Agenda"], 0);
    ui.hide().unwrap();
}
