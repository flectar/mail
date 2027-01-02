//! An event made from a message, and a new one, from the menu or the button
//! to the event that is stored.
use super::*;
use crate::mail_window_tests::{Event, Headless, WithEvents, seed_inbox};
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::{item_tree::ItemRc, window::WindowInner};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use std::{ops::ControlFlow, sync::mpsc};

/// 10 December 2026 at noon, UTC.
const SENT: i64 = 1_796_904_000_000;

/// The window with the calendar open, and a mailbox with these messages,
/// numbered from 1.
struct Calendar {
    app: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
    waiting: mpsc::Receiver<Event>,
    state: Rc<RefCell<InboxState>>,
    core: CoreMailSource,
    runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

/// An event's start and end in the store, and whether it lasts whole days.
type Times = (i64, Option<i64>, bool);

impl Calendar {
    fn new(messages: &'static [(&'static str, &'static str)]) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let (events, waiting) = mpsc::channel();
        let platform = WithEvents(Headless(window.clone()), events);
        slint::platform::set_platform(Box::new(platform)).unwrap();
        let app = AppWindow::new().unwrap();
        app.window().set_size(slint::PhysicalSize::new(1320, 1000));
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        let account = AccountRow {
            id: 1,
            ..Default::default()
        };
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![account])));
        app.set_active_view("calendar".into());
        app.global::<MotionSettings>().set_enabled(false);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let core = runtime
            .block_on(CoreMailSource::start(
                flectar_mail_core::config::Paths::for_tests(dir.path()),
                Arc::new(DevelopmentFileCredentialStore::new(
                    dir.path().join("credentials.json"),
                )),
                Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
            ))
            .unwrap();
        seed_inbox(&runtime, &core, messages.len() as i64);
        runtime
            .block_on(core.file_core().db.write(move |conn| {
                for (id, (subject, text)) in (1_i64..).zip(messages) {
                    conn.execute(
                        "UPDATE messages SET subject = ?2, date = ?3 WHERE id = ?1",
                        (id, subject, SENT),
                    )?;
                    conn.execute(
                        "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, ?2)",
                        (id, text),
                    )?;
                }
                Ok(())
            }))
            .unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let mut state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        );
        state.core = Some(core.clone());
        state.using_core = true;
        let state = Rc::new(RefCell::new(state));
        mail_work::register(&app, &state, runtime.handle());
        mail_view_model::choose_mailbox(&app, &state, runtime.handle(), Scope::UNIFIED_INBOX)
            .unwrap();
        for _ in 0..400 {
            if !mail_work::loading(&state.borrow()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            app.invoke_drain_navigation_updates();
        }
        assert_eq!(state.borrow().messages.len(), messages.len());

        let today = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let calendar = Rc::new(RefCell::new(LocalCalendarState::new(today)));
        let timing = Rc::new(RefCell::new(calendar_editor::EditorTiming::default()));
        let form = calendar_form::install(&app);
        calendar_editor_times::install(&app, Rc::clone(&timing));
        calendar_editor_actions::install(
            &app,
            &state,
            &calendar,
            runtime.handle(),
            &calendar_editor_actions::Editing {
                event_id: Rc::default(),
                occurrence: Rc::default(),
                opened: Rc::default(),
                timing,
                form,
            },
        );
        event_from_message::install(&app, &state, &calendar, runtime.handle());
        app.show().unwrap();
        Self {
            app,
            window,
            waiting,
            state,
            core,
            runtime,
            _dir: dir,
        }
    }

    /// Presses what has this label.
    fn press(&self, label: &str) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.app.window().request_redraw();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut vec![slint::Rgb8Pixel::default(); 1320 * 1000], 1320);
            });
        }
        let root = ItemRc::new_root(WindowInner::from_pub(self.app.window()).component());
        root.visit_descendants(|item| {
            let found = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.is_visible() && found.as_deref() == Some(label) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("nothing is called {label}"))
        .accessible_action(&AccessibilityAction::Default);
    }

    /// "Create event…" in the menu of the message `id`.
    fn create_from(&self, id: i32) {
        self.state.borrow_mut().selected_id = Some(id);
        self.app.global::<MessageEvent>().invoke_create();
        for _ in 0..1_000 {
            std::thread::sleep(Duration::from_millis(5));
            while let Ok(event) = self.waiting.try_recv() {
                event();
            }
            if self.app.get_calendar_editor_open() {
                return;
            }
        }
        panic!("the editor never opened");
    }

    /// The times the editor shows.
    fn shown(&self) -> (String, i32, String, i32, bool) {
        let fields = calendar_editor_times::fields(&self.app.global::<CalendarEditorTimes>());
        (
            fields.start_date,
            fields.start_minutes,
            fields.end_date,
            fields.end_minutes,
            fields.all_day,
        )
    }

    /// Saves the event with this title, and what the store then has of it.
    fn save(&self, title: &str) -> Times {
        self.press("Create");
        assert!(!self.app.get_calendar_editor_open(), "{title} wasn't saved");
        let (from, to) = (SENT - 86_400_000 * 9, SENT + 86_400_000 * 40);
        let events = self
            .runtime
            .block_on(self.core.load_events(from, to))
            .unwrap();
        let event = events
            .iter()
            .find(|event| event.summary.as_deref() == Some(title))
            .unwrap_or_else(|| panic!("{title} isn't stored"));
        (event.starts_at, event.ends_at, event.all_day)
    }
}

/// This time on a day of December 2026 on the clocks here.
fn local(day: u32, hour: u32) -> i64 {
    Local
        .with_ymd_and_hms(2026, 12, day, hour, 0, 0)
        .unwrap()
        .timestamp_millis()
}

/// The start of a day of December 2026 as whole days are stored.
fn midnight(day: u32) -> i64 {
    let day = NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
    day.and_time(chrono::NaiveTime::MIN)
        .and_utc()
        .timestamp_millis()
}

/// An event made from a message is stored with the times its editor showed,
/// also when nobody touches them.
#[test]
fn an_event_from_a_message_is_saved_as_it_shows() {
    let calendar = Calendar::new(&[
        ("Budget", "Meeting on December 15, 2026 from 14:00 to 16:00."),
        ("Holiday", "The office is closed on December 17, 2026."),
        ("Workshop", "The workshop runs December 21–23."),
    ]);
    calendar.create_from(1);
    let day = || "2026-12-15".to_owned();
    assert_eq!(calendar.shown(), (day(), 14 * 60, day(), 16 * 60, false));
    let hours = calendar.save("Budget");

    calendar.create_from(2);
    let (start, _, end, _, all_day) = calendar.shown();
    assert_eq!(
        (&*start, &*end, all_day),
        ("2026-12-17", "2026-12-17", true)
    );
    let day = calendar.save("Holiday");

    calendar.create_from(3);
    let (start, _, end, _, all_day) = calendar.shown();
    assert_eq!(
        (&*start, &*end, all_day),
        ("2026-12-21", "2026-12-23", true)
    );
    let days = calendar.save("Workshop");

    // Together, so that a failure says what became of each.
    assert_eq!(
        [hours, day, days],
        [
            (local(15, 14), Some(local(15, 16)), false),
            (midnight(17), Some(midnight(18)), true),
            (midnight(21), Some(midnight(24)), true),
        ]
    );
    calendar.app.hide().unwrap();
}

/// A new event is stored as it shows after All day was switched on, and after
/// it was switched on and off again.
#[test]
fn a_new_event_is_saved_as_it_shows_after_all_day_is_switched() {
    let calendar = Calendar::new(&[("Budget", "December 15, 2026 from 14:00 to 16:00")]);
    let app = &calendar.app;
    let opened = |title: &str| {
        app.invoke_calendar_open_editor();
        app.set_calendar_event_title(title.into());
    };
    opened("Hour");
    let hour = calendar.save("Hour");
    opened("Day");
    calendar.press("All day");
    assert!(calendar.shown().4);
    let day = calendar.save("Day");
    opened("Hour again");
    calendar.press("All day");
    calendar.press("All day");
    assert!(!calendar.shown().4);
    let hour_again = calendar.save("Hour again");

    // And from a message, whose two hours come back.
    calendar.create_from(1);
    calendar.press("All day");
    calendar.press("All day");
    let hours = calendar.save("Budget");

    assert_eq!(
        [hour, day, hour_again, hours],
        [
            (local(10, 9), Some(local(10, 10)), false),
            (midnight(10), Some(midnight(11)), true),
            (local(10, 9), Some(local(10, 10)), false),
            (local(15, 14), Some(local(15, 16)), false),
        ]
    );
    app.hide().unwrap();
}
