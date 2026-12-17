//! Tells that SQLite called one of the app's databases damaged (#869,
//! ui/store-damage.slint): once for each while the app runs, and one dialog
//! at a time. The core recognises the damage on its database threads
//! (`flectar_mail_core::db`), whichever statement runs into it.
//!
//! The dialog and the launch failure screen offer to repair the database
//! (#948). The core rebuilds it whole or leaves it as it is
//! (`flectar_mail_core::db::repair`), so neither asks what to give up.

use super::*;
use flectar_mail_core::db::StoreKind;
use flectar_mail_core::db::repair::{DAMAGED_FILE_KEPT_DAYS, Rebuild};
use flectar_mail_core::error::CoreError;
use std::collections::VecDeque;
use tokio::sync::oneshot;

/// How long the window stays clear between two dialogs. The second is then a
/// dialog of its own, with its own default button and its own wait before it
/// takes a key or a click, and not the first with other words.
const BETWEEN_DIALOGS: Duration = Duration::from_millis(300);

/// How often the window looks at a repair that runs: how far it has got,
/// and whether it ended.
pub(crate) const REPAIR_LOOK: Duration = Duration::from_millis(200);

/// A repair that runs.
pub(crate) struct Repair {
    /// How it ended, once it has.
    pub(crate) ended: oneshot::Receiver<Result<Rebuild, CoreError>>,
    /// How far it has got, from 0 to 1, while it fills a new file.
    pub(crate) progress: Box<dyn Fn() -> Option<f32>>,
}

/// Look at `repair` on `timer`, once every `look`, until it ends. `progress`
/// is told how far it has got, and `ended` how it ended.
pub(crate) fn watch_repair(
    timer: &Rc<Timer>,
    look: Duration,
    mut repair: Repair,
    progress: impl Fn(f32) + 'static,
    ended: impl FnOnce(Result<Rebuild, CoreError>) + 'static,
) {
    let looks = Rc::downgrade(timer);
    let mut ended = Some(ended);
    timer.start(slint::TimerMode::Repeated, look, move || {
        let outcome = match repair.ended.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => {
                if let Some(so_far) = (repair.progress)() {
                    progress(so_far);
                }
                return;
            }
            Ok(outcome) => outcome,
            Err(oneshot::error::TryRecvError::Closed) => Err(CoreError::Other(
                "the repair ended without saying how".into(),
            )),
        };
        if let Some(timer) = looks.upgrade() {
            timer.stop();
        }
        if let Some(ended) = ended.take() {
            ended(outcome);
        }
    });
}

/// How a repair ended, as the screens name it (ui/store-damage.slint), and
/// the lines the diagnostics end with for it. A table's name is the
/// schema's, and nothing of the user's.
pub(crate) fn repair_outcome(outcome: &Result<Rebuild, CoreError>) -> (&'static str, String) {
    match outcome {
        Ok(Rebuild::Whole(rebuilt)) => (
            "repaired",
            format!(
                "repair=repaired\nrepair_tables={}\nrepair_rows={}\n{}",
                rebuilt.tables,
                rebuilt.rows,
                if rebuilt.attachment_text_lost {
                    "repair_attachment_text=taken-again\n"
                } else {
                    ""
                },
            ),
        ),
        Ok(Rebuild::Unreadable { table, sqlite }) => (
            "unreadable",
            format!(
                "repair=unreadable\nrepair_table={}\nrepair_sqlite_error={sqlite}\n",
                table.as_deref().unwrap_or("none")
            ),
        ),
        Ok(Rebuild::InUse) => ("in-use", "repair=in-use\n".into()),
        Ok(Rebuild::NoRoom) => ("no-room", "repair=no-room\n".into()),
        Err(error) => ("failed", format!("repair=failed\nrepair_error={error}\n")),
    }
}

fn store_named(name: &str) -> Option<StoreKind> {
    [StoreKind::Mail, StoreKind::Calendar, StoreKind::Files]
        .into_iter()
        .find(|store| store.to_string() == name)
}

/// The damaged databases the window told of, and the ones it still has to.
#[derive(Clone)]
pub(crate) struct StoreDamageNotice {
    paths: Paths,
    told: Rc<RefCell<Told>>,
    between_dialogs: Duration,
    /// Starts the repair of a database. `None` when nothing can repair it.
    start_repair: Rc<dyn Fn(StoreKind) -> Option<Repair>>,
    /// Looks at the repair that runs, once every `repair_look`.
    repair_looks: Rc<Timer>,
    repair_look: Duration,
}

#[derive(Default)]
struct Told {
    /// Told of, or waiting to be.
    known: Vec<StoreKind>,
    /// Waiting for the dialog on screen to close, each with SQLite's words.
    /// The first stays here through the pause before its own dialog.
    waiting: VecDeque<(StoreKind, String)>,
}

impl StoreDamageNotice {
    /// `start_repair` starts the repair of a database the dialog tells of.
    pub(crate) fn new(
        app: &AppWindow,
        paths: &Paths,
        start_repair: impl Fn(StoreKind) -> Option<Repair> + 'static,
    ) -> Self {
        Self::with_pause(app, paths, BETWEEN_DIALOGS, REPAIR_LOOK, start_repair)
    }

    fn with_pause(
        app: &AppWindow,
        paths: &Paths,
        between_dialogs: Duration,
        repair_look: Duration,
        start_repair: impl Fn(StoreKind) -> Option<Repair> + 'static,
    ) -> Self {
        let notice = Self {
            paths: paths.clone(),
            told: Rc::default(),
            between_dialogs,
            start_repair: Rc::new(start_repair),
            repair_looks: Rc::default(),
            repair_look,
        };
        let dialog = app.global::<StoreDamage>();
        dialog.set_kept_days(DAMAGED_FILE_KEPT_DAYS as i32);
        let (repairs, window) = (notice.clone(), app.as_weak());
        dialog.on_repair_chosen(move || {
            if let Some(app) = window.upgrade() {
                repairs.repair(&app);
            }
        });
        let (next, window) = (notice.clone(), app.as_weak());
        dialog.on_closed(move || {
            // The next dialog is of a database nothing has repaired yet.
            if let Some(app) = window.upgrade() {
                app.global::<StoreDamage>().set_repair("".into());
            }
            if next.told.borrow().waiting.is_empty() {
                return;
            }
            let (next, window) = (next.clone(), window.clone());
            Timer::single_shot(next.between_dialogs, move || {
                let waiting = next.told.borrow_mut().waiting.pop_front();
                if let (Some((store, words)), Some(app)) = (waiting, window.upgrade()) {
                    next.show(&app, store, &words);
                }
            });
        });
        notice
    }

    /// Tell of each of `stores` the window has not told of, with SQLite's
    /// words for it.
    pub(crate) fn tell(&self, app: &AppWindow, stores: Vec<(StoreKind, String)>) {
        for (store, words) in stores {
            {
                let mut told = self.told.borrow_mut();
                if told.known.contains(&store) {
                    continue;
                }
                told.known.push(store);
                // Behind the dialog on screen, and behind the ones that
                // already wait for it.
                if app.global::<StoreDamage>().get_open() || !told.waiting.is_empty() {
                    told.waiting.push_back((store, words));
                    continue;
                }
            }
            self.show(app, store, &words);
        }
    }

    fn show(&self, app: &AppWindow, store: StoreKind, words: &str) {
        let dialog = app.global::<StoreDamage>();
        dialog.set_store(store.to_string().into());
        dialog.set_diagnostics(diagnostics(&self.paths, store, words).into());
        dialog.set_repair("".into());
        dialog.set_open(true);
    }

    /// Repair the database the dialog tells of, and have the dialog say how
    /// far the repair has got and how it ended.
    fn repair(&self, app: &AppWindow) {
        let dialog = app.global::<StoreDamage>();
        let Some(store) = store_named(&dialog.get_store()) else {
            return;
        };
        if dialog.get_repair() == "repairing" {
            return;
        }
        let Some(repair) = (self.start_repair)(store) else {
            self.repair_ended(
                app,
                store,
                &Err(CoreError::Other("nothing here repairs a database".into())),
            );
            return;
        };
        dialog.set_repair_progress(0.0);
        dialog.set_repair("repairing".into());
        let (window, ended_window, notice) = (app.as_weak(), app.as_weak(), self.clone());
        watch_repair(
            &self.repair_looks,
            self.repair_look,
            repair,
            move |so_far| {
                if let Some(app) = window.upgrade() {
                    app.global::<StoreDamage>().set_repair_progress(so_far);
                }
            },
            move |outcome| {
                if let Some(app) = ended_window.upgrade() {
                    notice.repair_ended(&app, store, &outcome);
                }
            },
        );
    }

    fn repair_ended(
        &self,
        app: &AppWindow,
        store: StoreKind,
        outcome: &Result<Rebuild, CoreError>,
    ) {
        let dialog = app.global::<StoreDamage>();
        let (how, lines) = repair_outcome(outcome);
        if how == "repaired" {
            // The core tells of new damage in a database that was repaired,
            // and so does the window.
            self.told.borrow_mut().known.retain(|known| *known != store);
            // The mail and calendar screens read again on the core's word.
            // The files screen reads as it opens, so an open one is told
            // here: it shows what it could not read before the repair.
            if store == StoreKind::Files && app.get_active_view() == "files" {
                app.global::<FilesUi>()
                    .invoke_command("refresh".into(), "".into(), "".into());
            }
        }
        dialog.set_diagnostics(format!("{}{lines}", dialog.get_diagnostics()).into());
        // What the repair could not read of the text inside attachments,
        // the core takes again, and the dialog says so.
        dialog.set_attachment_text_again(matches!(
            outcome,
            Ok(Rebuild::Whole(rebuilt)) if rebuilt.attachment_text_lost
        ));
        dialog.set_repair(how.into());
    }
}

/// What the launch failure screen says of a launch the damaged mail
/// database stopped. A launch goes on without the calendar and the files
/// database (#948), and the dialog tells of those.
pub(crate) fn launch_message() -> UiMessage {
    UiMessage::plain(
        "The mail database on this device is damaged. Mail on your mail servers is not affected. A repair keeps everything the database holds.",
    )
}

/// What Copy diagnostics copies for a damaged database: which one it is,
/// its file and SQLite's words. Nothing of the user's is in it but the path.
fn diagnostics(paths: &Paths, store: StoreKind, words: &str) -> String {
    format!(
        "Flectar Mail {}\nplatform={}\nabi={}\n{}sqlite_error={words}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        database_lines(paths, store),
    )
}

/// The diagnostics lines that name a damaged database: which one it is, its
/// file and the file's size. The launch failure screen's diagnostics end
/// with them when such a database stopped the launch.
pub(crate) fn database_lines(paths: &Paths, store: StoreKind) -> String {
    let file = match store {
        StoreKind::Mail => paths.db_file(),
        StoreKind::Calendar => paths.calendar_db_file(),
        StoreKind::Files => paths.files_db_file(),
    };
    let bytes =
        std::fs::metadata(&file).map_or_else(|_| "unknown".into(), |file| file.len().to_string());
    format!(
        "damaged_database={store}\ndatabase_file={}\ndatabase_bytes={bytes}\n",
        file.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    };

    struct Headless(Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    /// Repairs that the test ends by hand.
    #[derive(Default)]
    struct Repairs {
        started: RefCell<Vec<StoreKind>>,
        end: RefCell<Option<oneshot::Sender<Result<Rebuild, CoreError>>>>,
        so_far: Rc<Cell<Option<f32>>>,
    }

    impl Repairs {
        fn start(&self, store: StoreKind) -> Option<Repair> {
            self.started.borrow_mut().push(store);
            let (end, ended) = oneshot::channel();
            *self.end.borrow_mut() = Some(end);
            self.so_far.set(None);
            let so_far = Rc::clone(&self.so_far);
            Some(Repair {
                ended,
                progress: Box::new(move || so_far.get()),
            })
        }

        fn end(&self, outcome: Result<Rebuild, CoreError>) {
            let end = self.end.borrow_mut().take().unwrap();
            assert!(end.send(outcome).is_ok());
        }
    }

    /// Long enough for the look at a repair to be due, and that look.
    fn look() {
        std::thread::sleep(Duration::from_millis(5));
        slint::platform::update_timers_and_animations();
    }

    // One window for the whole test binary, so both walk through it in turn.
    #[test]
    fn the_dialog_tells_of_each_damaged_database_once_and_repairs_it() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        each_damaged_database_is_told_of_once_in_a_dialog_of_its_own(&app);
        a_repair_says_how_far_it_has_got_and_how_it_ended(&app);
    }

    fn each_damaged_database_is_told_of_once_in_a_dialog_of_its_own(app: &AppWindow) {
        let temp = tempfile::tempdir().unwrap();
        // No pause between two dialogs: the timer that shows the next one
        // is due at once.
        let notice = StoreDamageNotice::with_pause(
            app,
            &Paths::for_tests(temp.path()),
            Duration::ZERO,
            REPAIR_LOOK,
            |_| None,
        );
        let dialog = app.global::<StoreDamage>();
        assert!(!dialog.get_open());

        notice.tell(
            app,
            vec![
                (StoreKind::Mail, "malformed".into()),
                (StoreKind::Calendar, "no database".into()),
            ],
        );
        assert!(dialog.get_open());
        assert_eq!(dialog.get_store(), "mail");
        assert!(
            dialog
                .get_diagnostics()
                .contains("\nsqlite_error=malformed\n")
        );

        // Heard of again, as after lost events, it is not told of again.
        notice.tell(app, vec![(StoreKind::Mail, "malformed".into())]);
        // The dialog closes, and the window stays clear until the pause is
        // over. A database found meanwhile waits behind the one that waits.
        dialog.set_open(false);
        dialog.invoke_closed();
        notice.tell(app, vec![(StoreKind::Files, "short".into())]);
        assert!(!dialog.get_open());
        slint::platform::update_timers_and_animations();
        assert!(dialog.get_open());
        assert_eq!(dialog.get_store(), "calendar");
        assert!(
            dialog
                .get_diagnostics()
                .contains("\nsqlite_error=no database\n")
        );
        dialog.set_open(false);
        dialog.invoke_closed();
        slint::platform::update_timers_and_animations();
        assert!(dialog.get_open());
        assert_eq!(dialog.get_store(), "files");
        // After the last one nothing shows, and none is told of again.
        dialog.set_open(false);
        dialog.invoke_closed();
        slint::platform::update_timers_and_animations();
        assert!(!dialog.get_open());
        notice.tell(app, vec![(StoreKind::Calendar, "no database".into())]);
        assert!(!dialog.get_open());
    }

    fn a_repair_says_how_far_it_has_got_and_how_it_ended(app: &AppWindow) {
        let temp = tempfile::tempdir().unwrap();
        let repairs = Rc::new(Repairs::default());
        let starts = Rc::clone(&repairs);
        let notice = StoreDamageNotice::with_pause(
            app,
            &Paths::for_tests(temp.path()),
            Duration::ZERO,
            Duration::from_millis(1),
            move |store| starts.start(store),
        );
        let dialog = app.global::<StoreDamage>();
        assert_eq!(dialog.get_kept_days(), 14);
        notice.tell(app, vec![(StoreKind::Calendar, "malformed".into())]);
        assert!(dialog.get_open());
        assert_eq!(dialog.get_repair(), "");

        dialog.invoke_repair_chosen();
        assert_eq!(dialog.get_repair(), "repairing");
        assert_eq!(*repairs.started.borrow(), [StoreKind::Calendar]);
        // Chosen again while it runs, no second repair starts.
        dialog.invoke_repair_chosen();
        assert_eq!(repairs.started.borrow().len(), 1);
        // Each look says how far the repair has got.
        look();
        assert_eq!(dialog.get_repair_progress(), 0.0);
        repairs.so_far.set(Some(0.5));
        look();
        assert_eq!(dialog.get_repair_progress(), 0.5);
        assert_eq!(dialog.get_repair(), "repairing");

        // A repair that something outside the database stopped is offered
        // again, and starts from nothing.
        repairs.end(Ok(Rebuild::InUse));
        look();
        assert_eq!(dialog.get_repair(), "in-use");
        assert!(dialog.get_diagnostics().ends_with("\nrepair=in-use\n"));
        dialog.invoke_repair_chosen();
        assert_eq!(repairs.started.borrow().len(), 2);
        assert_eq!(dialog.get_repair(), "repairing");
        assert_eq!(dialog.get_repair_progress(), 0.0);
        repairs.end(Ok(Rebuild::Whole(flectar_mail_core::db::repair::Rebuilt {
            tables: 3,
            rows: 7,
            damaged_file: temp.path().join("kept"),
            attachment_text_lost: false,
        })));
        look();
        assert_eq!(dialog.get_repair(), "repaired");
        assert!(!dialog.get_attachment_text_again());
        assert!(dialog.get_open());

        // New damage in the repaired database is told of again, in a dialog
        // of its own that knows of no repair.
        notice.tell(app, vec![(StoreKind::Calendar, "malformed again".into())]);
        dialog.set_open(false);
        dialog.invoke_closed();
        assert_eq!(dialog.get_repair(), "");
        slint::platform::update_timers_and_animations();
        assert!(dialog.get_open());
        let diagnostics = dialog.get_diagnostics();
        assert!(diagnostics.contains("\nsqlite_error=malformed again\n"));
        assert!(!diagnostics.contains("repair="));

        // A repair that could not read the database says where it stopped,
        // and the database stays told of.
        dialog.invoke_repair_chosen();
        repairs.end(Ok(Rebuild::Unreadable {
            table: Some("calendar_events".into()),
            sqlite: "malformed (SQLite result code 11)".into(),
        }));
        look();
        assert_eq!(dialog.get_repair(), "unreadable");
        assert!(dialog.get_diagnostics().ends_with(
            "\nrepair=unreadable\nrepair_table=calendar_events\nrepair_sqlite_error=malformed (SQLite result code 11)\n"
        ));
        dialog.set_open(false);
        dialog.invoke_closed();
        notice.tell(app, vec![(StoreKind::Calendar, "malformed again".into())]);
        slint::platform::update_timers_and_animations();
        assert!(!dialog.get_open());

        // The files screen reads again after a repair of its database
        // while it is the screen on show, and only then.
        let refreshes = Rc::new(Cell::new(0));
        let counted = Rc::clone(&refreshes);
        app.global::<FilesUi>().on_command(move |action, _, _| {
            if action == "refresh" {
                counted.set(counted.get() + 1);
            }
        });
        let files_repaired = || {
            notice.tell(app, vec![(StoreKind::Files, "malformed".into())]);
            dialog.invoke_repair_chosen();
            repairs.end(Ok(Rebuild::Whole(flectar_mail_core::db::repair::Rebuilt {
                tables: 8,
                rows: 0,
                damaged_file: temp.path().join("kept"),
                attachment_text_lost: false,
            })));
            look();
            assert_eq!(dialog.get_repair(), "repaired");
            dialog.set_open(false);
            dialog.invoke_closed();
        };
        files_repaired();
        assert_eq!(refreshes.get(), 0);
        app.set_active_view("files".into());
        files_repaired();
        assert_eq!(refreshes.get(), 1);
        app.set_active_view("mail".into());

        // A repair that ends without a word failed.
        notice.tell(app, vec![(StoreKind::Files, "short".into())]);
        dialog.invoke_repair_chosen();
        drop(repairs.end.borrow_mut().take());
        look();
        assert_eq!(dialog.get_repair(), "failed");
        assert!(
            dialog
                .get_diagnostics()
                .contains("\nrepair=failed\nrepair_error=")
        );
        dialog.set_open(false);
        dialog.invoke_closed();

        // A repair that could not read the text inside attachments says
        // that search reads it again.
        notice.tell(app, vec![(StoreKind::Mail, "malformed".into())]);
        dialog.invoke_repair_chosen();
        repairs.end(Ok(Rebuild::Whole(flectar_mail_core::db::repair::Rebuilt {
            tables: 67,
            rows: 1200,
            damaged_file: temp.path().join("kept"),
            attachment_text_lost: true,
        })));
        look();
        assert_eq!(dialog.get_repair(), "repaired");
        assert!(dialog.get_attachment_text_again());
        assert!(dialog.get_diagnostics().ends_with(
            "\nrepair=repaired\nrepair_tables=67\nrepair_rows=1200\nrepair_attachment_text=taken-again\n"
        ));
        dialog.set_open(false);
        dialog.invoke_closed();

        // And so did one that nothing could start.
        let notice = StoreDamageNotice::with_pause(
            app,
            &Paths::for_tests(temp.path()),
            Duration::ZERO,
            REPAIR_LOOK,
            |_| None,
        );
        notice.tell(app, vec![(StoreKind::Mail, "malformed".into())]);
        dialog.invoke_repair_chosen();
        assert_eq!(dialog.get_repair(), "failed");
        dialog.set_open(false);
        dialog.invoke_closed();
    }

    #[test]
    fn a_repairs_end_has_a_name_and_diagnostics() {
        let name = |outcome| repair_outcome(&outcome);
        assert_eq!(
            name(Ok(Rebuild::Whole(flectar_mail_core::db::repair::Rebuilt {
                tables: 67,
                rows: 1200,
                damaged_file: "kept".into(),
                attachment_text_lost: true,
            }))),
            (
                "repaired",
                "repair=repaired\nrepair_tables=67\nrepair_rows=1200\nrepair_attachment_text=taken-again\n"
                    .to_string()
            )
        );
        assert_eq!(
            name(Ok(Rebuild::Whole(flectar_mail_core::db::repair::Rebuilt {
                tables: 15,
                rows: 0,
                damaged_file: "kept".into(),
                attachment_text_lost: false,
            }))),
            (
                "repaired",
                "repair=repaired\nrepair_tables=15\nrepair_rows=0\n".to_string()
            )
        );
        assert_eq!(
            name(Ok(Rebuild::Unreadable {
                table: None,
                sqlite: "file is not a database (SQLite result code 26)".into(),
            })),
            (
                "unreadable",
                "repair=unreadable\nrepair_table=none\nrepair_sqlite_error=file is not a database (SQLite result code 26)\n"
                    .to_string()
            )
        );
        assert_eq!(
            name(Ok(Rebuild::InUse)),
            ("in-use", "repair=in-use\n".to_string())
        );
        assert_eq!(
            name(Ok(Rebuild::NoRoom)),
            ("no-room", "repair=no-room\n".to_string())
        );
        assert_eq!(
            name(Err(CoreError::Other("short write".into()))),
            (
                "failed",
                "repair=failed\nrepair_error=short write\n".to_string()
            )
        );
    }

    #[test]
    fn the_diagnostics_name_the_database_its_file_and_sqlites_words() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        paths.ensure().unwrap();
        std::fs::write(paths.calendar_db_file(), [0; 12]).unwrap();
        let text = diagnostics(
            &paths,
            StoreKind::Calendar,
            "file is not a database (SQLite result code 26)",
        );
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(
            lines[0],
            concat!("Flectar Mail ", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(
            lines[3..],
            [
                "damaged_database=calendar".to_string(),
                format!("database_file={}", paths.calendar_db_file().display()),
                "database_bytes=12".to_string(),
                "sqlite_error=file is not a database (SQLite result code 26)".to_string(),
            ]
        );
        // A file that went away since says so.
        assert!(
            diagnostics(&paths, StoreKind::Files, "gone").contains("\ndatabase_bytes=unknown\n")
        );

        // A launch that the database stopped names it the same way, after
        // what every failed launch reports.
        let launch = startup_diagnostics(&paths, "id-1", "damaged", Some(StoreKind::Calendar));
        let lines = launch.lines().collect::<Vec<_>>();
        assert_eq!(lines[8], "startup_error=damaged");
        assert_eq!(
            lines[9..],
            [
                "damaged_database=calendar".to_string(),
                format!("database_file={}", paths.calendar_db_file().display()),
                "database_bytes=12".to_string(),
            ]
        );
        assert_eq!(
            startup_diagnostics(&paths, "id-1", "other", None)
                .lines()
                .count(),
            9
        );
    }
}
