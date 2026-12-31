//! Drive the production event details and view tabs without a display or a
//! real account.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::layout::Orientation;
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
    import { InvitationCard } from "../ui/components/invitation-card.slint";
    import { AppTheme } from "../ui/design-system.slint";
    export { Invitation } from "../ui/invitation.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { CancellationNotice, EventDeletion } from "../ui/event-deletion.slint";
    // The card above a message that carries an invitation.
    export component InvitationHarness inherits Window {
        preferred-width: 640px;
        preferred-height: 480px;
        init => { Palette.color-scheme = ColorScheme.light; }
        VerticalLayout {
            alignment: start;
            InvitationCard { }
        }
    }
    export component CalendarEditHarness inherits Window {
        preferred-width: 800px;
        preferred-height: 720px;
        in property <CalendarEventRow> event;
        in property <int> reveal;
        in property <bool> compact: false;
        in-out property <string> view-mode: "week";
        in-out property <bool> dark: false;
        in property <string> period-title: "Dec 14 – 20, 2026";
        in property <string> date-samples: "Wed, May 20, 2026";
        callback edited(int);
        callback deleted(int);
        // The occurrence it is about, empty for the whole event.
        out property <string> deleted-occurrence: "none";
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
            period-title: root.period-title;
            date-samples: root.date-samples;
            week-label: "Week 51";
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
            delete-event(id, occurrence) => {
                root.deleted-occurrence = occurrence;
                root.deleted(id);
            }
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
        deletable: true,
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
        click(&ui, 210., 648.);
        render(&window, &format!("{name}-delete"));
        assert_eq!(deleted.get(), 0);
        activate(&ui, AccessibleRole::Button, "Keep event");
        render(&window, &format!("{name}-kept"));
        click(&ui, 500., 648.);
        assert_eq!(edited.get(), 42);
        assert_eq!(deleted.get(), 0);
    }
    ui.set_reveal(ui.get_reveal() + 1);
    render(&window, "synced-reopened");
    activate(&ui, AccessibleRole::Button, "Delete");
    render(&window, "synced-confirm");
    assert_eq!(deleted.get(), 0);
    activate(&ui, AccessibleRole::Button, "Delete event");
    assert_eq!(deleted.replace(0), 42);

    event.editable = false;
    event.deletable = false;
    ui.set_event(event.clone());
    ui.set_reveal(ui.get_reveal() + 1);
    render(&window, "read-only");
    let buttons = shown_with_role(&ui, AccessibleRole::Button);
    assert!(
        !buttons
            .iter()
            .any(|label| label == "Delete" || label == "Edit")
    );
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

/// The question before an event is deleted: what it says of the guests, and
/// that a series this app can't read the rule of goes whole.
#[test]
fn the_question_says_who_hears_of_it_and_when_a_series_goes_whole() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(800, 720));
    ui.global::<MotionSettings>().set_enabled(false);
    let notice = Rc::new(Cell::new(CancellationNotice::NoGuests));
    let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
    let (answer, asking) = (notice.clone(), asked.clone());
    ui.global::<EventDeletion>()
        .on_notice(move |id, occurrence| {
            asking.borrow_mut().push((id, occurrence.to_string()));
            answer.get()
        });
    ui.show().unwrap();

    let appointment = CalendarEventRow {
        id: 42,
        editable: true,
        deletable: true,
        title: "Planning".into(),
        source: "provider".into(),
        provider: "generic".into(),
        calendar: "Personal (CalDAV)".into(),
        account: "owner@calendar.example".into(),
        date_label: "10 December 2026".into(),
        detail: "09:00 – 10:00".into(),
        ..Default::default()
    };
    let meeting = CalendarEventRow {
        organizer: "owner@calendar.example".into(),
        attendees: "Guest".into(),
        ..appointment.clone()
    };
    let unread = CalendarEventRow {
        recurrence: "RSCALE=CHINESE;FREQ=YEARLY".into(),
        ..appointment.clone()
    };
    let one_of_many = CalendarEventRow {
        recurrence: "FREQ=WEEKLY".into(),
        recurrence_id: "1796893200000".into(),
        ..meeting.clone()
    };
    let told = "Its guests will be told that it's cancelled.";
    let not_told = "Its guests won't be told that it's cancelled.";
    let may_be_told = "Its guests may be told that it's cancelled.";
    let (once, repeating) = ("Delete this event?", "Delete a repeating event?");
    let cases = [
        (
            "appointment",
            &appointment,
            CancellationNotice::NoGuests,
            "",
            once,
            "Delete event",
            None,
        ),
        (
            "meeting-told",
            &meeting,
            CancellationNotice::Told,
            told,
            once,
            "Delete event",
            None,
        ),
        (
            "meeting-not-told",
            &meeting,
            CancellationNotice::NotTold,
            not_told,
            once,
            "Delete event",
            None,
        ),
        (
            "meeting-may-be-told",
            &meeting,
            CancellationNotice::MayBeTold,
            may_be_told,
            once,
            "Delete event",
            None,
        ),
        (
            "unread-series",
            &unread,
            CancellationNotice::NoGuests,
            "",
            repeating,
            "Delete all events",
            None,
        ),
        (
            "one-of-a-series",
            &one_of_many,
            CancellationNotice::Told,
            told,
            repeating,
            "Delete this event",
            Some("Delete all events"),
        ),
    ];
    for (width, screen) in [(800, ""), (360, "-phone")] {
        ui.set_compact(width < 800);
        ui.window().set_size(slint::PhysicalSize::new(width, 720));
        for (name, event, answer, sentence, title, confirm, alternative) in &cases {
            let name = format!("question-{name}{screen}");
            notice.set(*answer);
            ui.set_event((*event).clone());
            ui.set_reveal(ui.get_reveal() + 1);
            render(&window, &format!("{name}-details"));
            asked.borrow_mut().clear();
            activate(&ui, AccessibleRole::Button, "Delete");
            render(&window, &name);
            // It is asked anew for each question, about what it offers.
            let occurrence = event.recurrence_id.to_string();
            assert_eq!(*asked.borrow(), [(42, occurrence.clone())], "{name}");
            let words = shown_with_role(&ui, AccessibleRole::Text).join("\n");
            assert!(words.contains(title), "{name}: {words}");
            for other in [told, not_told, may_be_told] {
                assert_eq!(words.contains(other), other == *sentence, "{name}: {words}");
            }
            let buttons = shown_with_role(&ui, AccessibleRole::Button);
            for label in ["Delete event", "Delete this event", "Delete all events"] {
                let offered = label == *confirm || Some(label) == *alternative;
                let shown = buttons.iter().any(|button| button == label);
                assert_eq!(shown, offered, "{name}: {label}");
            }
            activate(&ui, AccessibleRole::Button, confirm);
            render(&window, &format!("{name}-deleted"));
            assert_eq!(ui.get_deleted_occurrence(), occurrence, "{name}");
        }
    }
    ui.hide().unwrap();
}

/// The labels of the shown elements with `role`, in tree order. Assistive
/// technology is told that the others are hidden.
fn shown_with_role(ui: &impl ComponentHandle, role: AccessibleRole) -> Vec<String> {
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

/// Activates the shown element with `role` labelled `label`, as assistive
/// technology does.
fn activate(ui: &impl ComponentHandle, role: AccessibleRole, label: &str) {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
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
        .unwrap_or_else(|| panic!("no shown {label:?}"))
        .accessible_action(&AccessibilityAction::Default);
}

/// The answer to an invitation in a shared mailbox is its owner's, as are the
/// calendars its events leave.
#[test]
fn event_details_say_whose_answer_and_calendar_it_is() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    // Tall enough to show the details whole.
    ui.window().set_size(slint::PhysicalSize::new(800, 1400));
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    let from_theirs = "This event will be removed from the shared calendar.";
    let from_mine = "This event will be removed from your calendar.";
    for (someone_elses, in_shared_calendar, answer, removal) in [
        (false, false, "MY RESPONSE", from_mine),
        (true, true, "RESPONSE", from_theirs),
        // One known from the mail there is on this device alone.
        (true, false, "RESPONSE", from_mine),
    ] {
        for answerable in [true, false] {
            ui.set_event(CalendarEventRow {
                id: 42,
                editable: true,
                deletable: true,
                answerable,
                someone_elses,
                in_shared_calendar,
                rsvp_status: "ACCEPTED".into(),
                title: "Review".into(),
                source: "provider".into(),
                provider: "jmap".into(),
                calendar: "Planning (JMAP)".into(),
                account: "team@calendar.example".into(),
                date_label: "10 December 2026".into(),
                detail: "09:00 – 10:00".into(),
                ..Default::default()
            });
            ui.set_reveal(ui.get_reveal() + 1);
            let shot = format!("{someone_elses}-{in_shared_calendar}-{answerable}");
            render(&window, &format!("answer-{shot}"));
            let responses = shown_with_role(&ui, AccessibleRole::Text)
                .into_iter()
                .filter(|text| text.ends_with("RESPONSE"))
                .collect::<Vec<_>>();
            assert_eq!(responses, [answer]);
            let buttons = shown_with_role(&ui, AccessibleRole::Button);
            assert_eq!(
                buttons.iter().any(|button| button == "Accept"),
                answerable,
                "{buttons:?}"
            );
        }
        activate(&ui, AccessibleRole::Button, "Delete");
        let shot = format!("{someone_elses}-{in_shared_calendar}");
        render(&window, &format!("removal-{shot}"));
        let texts = shown_with_role(&ui, AccessibleRole::Text);
        assert!(texts.iter().any(|text| text == removal), "{texts:?}");
        activate(&ui, AccessibleRole::Button, "Keep event");
        render(&window, &format!("kept-{shot}"));
    }
    ui.hide().unwrap();
}

/// So is an invitation in its mail, and the card says so where the user can't
/// answer it.
#[test]
fn an_invitation_says_whose_it_is() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = InvitationHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(640, 480));
    ui.global::<MotionSettings>().set_enabled(false);
    let card = ui.global::<Invitation>();
    card.set_kind("request".into());
    card.set_title("Review".into());
    card.set_organizer("Carol".into());
    card.set_invited(true);
    card.set_answerable(true);
    ui.show().unwrap();
    let texts = |name: &str| {
        render(&window, name);
        shown_with_role(&ui, AccessibleRole::Text)
    };
    let says = |texts: &[String], text: &str| texts.iter().any(|shown| shown == text);

    let shown = texts("invitation-own");
    assert!(says(&shown, "Carol invited you"), "{shown:?}");
    card.set_owner("Alice".into());
    let shown = texts("invitation-shared");
    assert!(says(&shown, "Invitation from Carol"), "{shown:?}");
    assert!(shown_with_role(&ui, AccessibleRole::Button).contains(&"Accept".to_owned()));
    let unanswerable = "You can't answer this invitation for Alice.";
    assert!(!says(&shown, unanswerable), "{shown:?}");

    // Who isn't on its guest list may answer, for themselves or its owner.
    card.set_invited(false);
    let shown = texts("invitation-shared-unlisted");
    let unlisted = "Alice isn't on the guest list, so the organizer may not count the answer.";
    assert!(says(&shown, unlisted), "{shown:?}");
    card.set_invited(true);

    card.set_answerable(false);
    card.set_owners_alone(true);
    let shown = texts("invitation-owners-alone");
    assert!(says(&shown, unanswerable), "{shown:?}");
    assert!(shown_with_role(&ui, AccessibleRole::Button).is_empty());

    // Their answer is theirs too.
    card.set_owners_alone(false);
    card.set_my_answer("ACCEPTED".into());
    let shown = texts("invitation-answered");
    assert!(says(&shown, "Alice accepted the invitation"), "{shown:?}");
    card.set_owner("".into());
    let shown = texts("invitation-own-answered");
    assert!(says(&shown, "You accepted"), "{shown:?}");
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
        ["Day", "Week", "Month", "Agenda"]
    );
    assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), ["Week"]);
    for (label, mode) in [
        ("Day", "day"),
        ("Month", "month"),
        ("Agenda", "agenda"),
        ("Week", "week"),
    ] {
        activate(&ui, AccessibleRole::Tab, label);
        render(&window, &format!("view-tabs-{mode}"));
        assert_eq!(ui.get_view_mode(), mode);
        assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), [label]);
    }

    // A phone shows the month for the day and week views, and has no tab for
    // them.
    ui.window().set_size(slint::PhysicalSize::new(390, 780));
    ui.set_compact(true);
    render(&window, "view-tabs-phone-month");
    assert_eq!(shown_with_role(&ui, AccessibleRole::TabList), ["Calendar"]);
    assert_eq!(
        shown_with_role(&ui, AccessibleRole::Tab),
        ["Month", "Agenda"]
    );
    assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), ["Month"]);
    activate(&ui, AccessibleRole::Tab, "Agenda");
    render(&window, "view-tabs-phone-agenda");
    assert_eq!(ui.get_view_mode(), "agenda");
    assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), ["Agenda"]);
    ui.hide().unwrap();
}

/// No button of the toolbar is pushed out of a narrower window.
#[test]
fn the_toolbars_buttons_stay_in_the_window() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    for width in (600..=900).step_by(10) {
        ui.window().set_size(slint::PhysicalSize::new(width, 720));
        // The toolbar takes its new width in a change handler.
        render(&window, "toolbar");
        render(&window, &format!("toolbar-{width}"));
        let inner = WindowInner::from_pub(ui.window());
        let more = ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                let label = item.accessible_string_property(AccessibleStringProperty::Label);
                if label.as_deref() == Some("More calendar actions") && item.is_visible() {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap();
        let end = more.map_to_window(more.geometry().max());
        assert!(end.x <= width as f32, "{} at {width}", end.x);
    }
    ui.hide().unwrap();
}

/// How wide the shown text `text` is, and how wide it would need to be.
fn text_width(ui: &CalendarEditHarness, text: &str) -> Option<(f32, f32)> {
    let inner = WindowInner::from_pub(ui.window());
    let adapter = inner.window_adapter();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.accessible_role() != AccessibleRole::Text
            || label.as_deref() != Some(text)
            || !item.is_visible()
        {
            return ControlFlow::Continue(());
        }
        let needed = item
            .borrow()
            .as_ref()
            .layout_info(Orientation::Horizontal, -1., &adapter, item)
            .preferred;
        ControlFlow::Break((item.geometry().width(), needed))
    })
}

/// Gives the window this width and lets the toolbar settle: it takes it in a
/// change handler.
fn resize(ui: &CalendarEditHarness, window: &Rc<MinimalSoftwareWindow>, width: u32) {
    ui.window().set_size(slint::PhysicalSize::new(width, 720));
    for _ in 0..3 {
        render(window, "toolbar-resized");
    }
}

/// The tabs stay only where the longest date is whole beside them, whatever
/// the language.
#[test]
fn the_tabs_leave_room_for_a_whole_date() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.set_view_mode("day".into());
    ui.show().unwrap();
    for date in ["Wed, May 20, 2026", "dom., 23 de ago. de 2026"] {
        ui.set_period_title(date.into());
        ui.set_date_samples(format!("seg., 1\n{date}").into());
        let narrowest = (650..=1000)
            .step_by(4)
            .find(|width| {
                resize(&ui, &window, *width);
                let (width, needed) = text_width(&ui, date).unwrap();
                assert!(width >= needed, "{date} has {width} of {needed}");
                !shown_with_role(&ui, AccessibleRole::Tab).is_empty()
            })
            .unwrap();
        assert!(narrowest > 650, "{date}");
    }
    ui.hide().unwrap();
}

/// The week's number shows only beside a title that is whole.
#[test]
fn the_weeks_number_goes_before_the_title_is_cut() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    let title = "28 de dezembro de 2026 – 3 de janeiro de 2027";
    ui.set_period_title(title.into());
    let (mut cut, mut numbered) = (0, 0);
    for width in (650..=1200).step_by(10) {
        resize(&ui, &window, width);
        let (has, needed) = text_width(&ui, title).unwrap();
        let number = text_width(&ui, "Week 51").is_some();
        assert!(!number || has >= needed, "{has} of {needed} at {width}");
        cut += u32::from(has < needed);
        numbered += u32::from(number);
    }
    assert!(cut > 0 && numbered > 0, "{cut} cut, {numbered} numbered");
    ui.hide().unwrap();
}

/// The keyboard stays on the view's choice as the tabs and the menu button
/// take turns.
#[test]
fn the_focus_goes_with_the_views_choice() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    resize(&ui, &window, 900);
    // Only the tabs answer to the arrow.
    let on_tabs = (0..20).any(|_| {
        press(&ui, Key::Tab);
        press(&ui, Key::RightArrow);
        ui.get_view_mode() == "month"
    });
    assert!(on_tabs);

    resize(&ui, &window, 600);
    assert!(shown_with_role(&ui, AccessibleRole::Tab).is_empty());
    resize(&ui, &window, 900);
    press(&ui, Key::LeftArrow);
    assert_eq!(ui.get_view_mode(), "week");

    resize(&ui, &window, 600);
    press(&ui, Key::Return);
    render(&window, "view-menu-by-key");
    assert_eq!(WindowInner::from_pub(ui.window()).active_popups().len(), 1);
    ui.hide().unwrap();
}

/// Where the tabs would cut the title, a button with a menu takes their place.
#[test]
fn a_menu_chooses_the_view_where_the_tabs_do_not_fit() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    ui.set_period_title("Wed, May 20, 2026".into());
    let title_is_whole = || {
        let (width, needed) = text_width(&ui, "Wed, May 20, 2026").unwrap();
        width >= needed
    };
    let has_menu = || shown_with_role(&ui, AccessibleRole::Button).contains(&"Calendar".into());

    resize(&ui, &window, 900);
    assert_eq!(shown_with_role(&ui, AccessibleRole::Tab).len(), 4);
    assert!(!has_menu());
    assert!(title_is_whole());

    resize(&ui, &window, 600);
    assert!(shown_with_role(&ui, AccessibleRole::Tab).is_empty());
    assert!(has_menu());
    assert!(title_is_whole());
    for (label, mode) in [
        ("Day", "day"),
        ("Month", "month"),
        ("Agenda", "agenda"),
        ("Week", "week"),
    ] {
        activate(&ui, AccessibleRole::Button, "Calendar");
        render(&window, &format!("view-menu-open-{mode}"));
        let inner = WindowInner::from_pub(ui.window());
        let menu = inner.active_popups().last().unwrap().component.clone();
        ItemRc::new_root(menu)
            .visit_descendants(|item| {
                let name = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.accessible_role() == AccessibleRole::Button
                    && item.is_visible()
                    && name.as_deref() == Some(label)
                {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap()
            .accessible_action(&AccessibilityAction::Default);
        render(&window, &format!("view-menu-{mode}"));
        assert_eq!(ui.get_view_mode(), mode);
        assert_eq!(shown_with_role(&ui, AccessibleRole::TabPanel), [label]);
    }
    ui.hide().unwrap();
}

fn details_shown(ui: &CalendarEditHarness) -> bool {
    shown_with_role(ui, AccessibleRole::Groupbox)
        .iter()
        .any(|label| label == "Event details")
}

/// An opened event takes the keyboard, so Escape closes it and Tab stays
/// on its controls rather than moving to the calendar behind.
#[test]
fn escape_closes_an_opened_event() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = CalendarEditHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(800, 720));
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();
    ui.set_event(CalendarEventRow {
        id: 42,
        editable: true,
        deletable: true,
        title: "Appointment from another client".into(),
        source: "local".into(),
        provider: "local".into(),
        calendar: "Personal".into(),
        account: "owner@calendar.example".into(),
        date_label: "10 December 2026".into(),
        detail: "09:00 – 10:00".into(),
        ..Default::default()
    });
    ui.set_reveal(ui.get_reveal() + 1);
    render(&window, "escape-open");
    assert!(details_shown(&ui));

    // Tab stays in the details, including after the last control.
    for _ in 0..12 {
        press(&ui, Key::Tab);
    }
    render(&window, "escape-tab");
    assert!(details_shown(&ui));

    press(&ui, Key::Escape);
    render(&window, "escape-closed");
    assert!(!details_shown(&ui));

    // Escape on the delete question keeps the event. The app then gives the
    // focus back to the details, which form_keyboard.rs checks in its window.
    ui.set_reveal(ui.get_reveal() + 1);
    render(&window, "escape-reopen");
    activate(&ui, AccessibleRole::Button, "Delete");
    render(&window, "escape-delete");
    press(&ui, Key::Escape);
    render(&window, "escape-kept");
    assert!(details_shown(&ui));
    ui.hide().unwrap();
}
