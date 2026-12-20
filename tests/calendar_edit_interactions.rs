//! Drive the production event details and view tabs without a display or a
//! real account.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    import { CalendarEventRow } from "../ui/models.slint";
    import { FunctionalCalendarView } from "../ui/components/calendar.slint";
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export component CalendarEditHarness inherits Window {
        preferred-width: 800px;
        preferred-height: 720px;
        in property <CalendarEventRow> event;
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

/// The shown tab labelled `label`.
fn tab(ui: &CalendarEditHarness, label: &str) -> ItemRc {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.accessible_role() == AccessibleRole::Tab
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
        .unwrap_or_else(|| panic!("no shown tab {label:?}"))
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
    ui.hide().unwrap();
}
