//! Tells that SQLite called one of the app's databases damaged (#869,
//! ui/store-damage.slint): once for each while the app runs, and one dialog
//! at a time. The core recognises the damage on its database threads
//! (`flectar_mail_core::db`), whichever statement runs into it.
//!
//! The dialog and the launch failure screen offer to repair the database
//! (#948). The core rebuilds it whole or leaves it as it is
//! (`flectar_mail_core::db::repair`), so neither asks what to give up.
//!
//! A mail database that a repair cannot read all of starts over from what
//! still reads (`flectar_mail_core::start_over`), once the user chose that.
//! It does so before a core has the database open: at once on the launch
//! failure screen, and as the app opens next when the dialog was asked
//! while it ran. The dialog then says what was kept, as the new database
//! has it, until it is closed: a launch that ends before that leaves it to
//! the next one.

use super::*;
use flectar_mail_core::db::StoreKind;
use flectar_mail_core::db::repair::{DAMAGED_FILE_KEPT_DAYS, Rebuild};
use flectar_mail_core::error::CoreError;
use flectar_mail_core::start_over::{MailKept, MailStartOver};
use std::collections::VecDeque;
use tokio::sync::oneshot;

/// How long the window stays clear between two dialogs. The second is then a
/// dialog of its own, with its own default button and its own wait before it
/// takes a key or a click, and not the first with other words.
const BETWEEN_DIALOGS: Duration = Duration::from_millis(300);

/// How often the window looks at a repair that runs: how far it has got,
/// and whether it ended.
pub(crate) const REPAIR_LOOK: Duration = Duration::from_millis(200);

/// A repair that runs, or a start over, which ends with what it kept.
pub(crate) struct Repair<T = Rebuild> {
    /// How it ended, once it has.
    pub(crate) ended: oneshot::Receiver<Result<T, CoreError>>,
    /// How far it has got, from 0 to 1, while it fills a new file.
    pub(crate) progress: Box<dyn Fn() -> Option<f32>>,
}

/// Look at `repair` on `timer`, once every `look`, until it ends. `progress`
/// is told how far it has got, and `ended` how it ended.
pub(crate) fn watch_repair<T: 'static>(
    timer: &Rc<Timer>,
    look: Duration,
    mut repair: Repair<T>,
    progress: impl Fn(f32) + 'static,
    ended: impl FnOnce(Result<T, CoreError>) + 'static,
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

/// How starting the mail database over ended, as the screens name it, and
/// the lines the diagnostics end with for it: how many of each there were,
/// and nothing of the user's.
pub(crate) fn start_over_outcome(
    outcome: &Result<MailStartOver, CoreError>,
) -> (&'static str, String) {
    match outcome {
        Ok(MailStartOver::Done(kept)) => (
            "done",
            format!(
                "start_over=done\nstart_over_accounts={}\nstart_over_accounts_lost={}\n\
                 start_over_messages={}\nstart_over_recovered={}\nstart_over_unsent={}\n\
                 start_over_unsent_gone={}\nstart_over_scheduled={}\n\
                 start_over_unreadable={}\n\
                 start_over_settings_reset={}\nstart_over_rules_off={}\n\
                 start_over_agents_off={}\nstart_over_sync_off={}\n",
                kept.accounts,
                kept.accounts_lost,
                kept.messages,
                kept.recovered,
                kept.unsent,
                kept.unsent_gone,
                kept.scheduled,
                kept.unreadable,
                kept.settings_reset,
                kept.rules_off,
                kept.agents_off,
                kept.sync_off,
            ),
        ),
        Ok(MailStartOver::InUse) => ("in-use", "start_over=in-use\n".into()),
        Ok(MailStartOver::NoRoom) => ("no-room", "start_over=no-room\n".into()),
        Err(error) => (
            "failed",
            format!("start_over=failed\nstart_over_error={error}\n"),
        ),
    }
}

/// What a start over kept, as the dialog shows it.
fn kept_shown(kept: &MailKept) -> StartOverKept {
    let count = |many: u64| i32::try_from(many).unwrap_or(i32::MAX);
    StartOverKept {
        accounts_kept: kept.accounts > 0,
        accounts_lost: kept.accounts_lost > 0,
        messages: count(kept.messages),
        recovered: count(kept.recovered),
        unsent: count(kept.unsent),
        unsent_gone: count(kept.unsent_gone),
        // Flectar Mail Sync shares the sends that wait for a later time.
        scheduled_elsewhere: kept.sync_off && kept.scheduled > 0,
        unreadable: count(kept.unreadable),
        settings_reset: kept.settings_reset,
        rules_off: count(kept.rules_off.into()),
        sync_off: kept.sync_off,
        agents_off: kept.agents_off,
        folder: kept.folder.as_str().into(),
        // None where no file is named or the one that was is gone: an
        // account's removal takes it along.
        damaged_file_days: flectar_mail_core::db::repair::days_left(&kept.damaged_file)
            .map_or(0, count),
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
    /// The user closed the dialog that says what a start over kept.
    told_of_start_over: Rc<dyn Fn()>,
}

/// Ends the app, where it can end itself: a start over the dialog was asked
/// for runs as the app opens next.
pub(crate) type Quit = Rc<dyn Fn(&AppWindow)>;

#[derive(Default)]
struct Told {
    /// Told of, or waiting to be.
    known: Vec<StoreKind>,
    /// Waiting for the dialog on screen to close, each with SQLite's words.
    /// The first stays here through the pause before its own dialog.
    waiting: VecDeque<(StoreKind, String)>,
}

impl StoreDamageNotice {
    /// `start_repair` starts the repair of a database the dialog tells of,
    /// `quit` ends the app once starting over was chosen, and
    /// `told_of_start_over` is called once the user has closed the dialog
    /// that says what a start over kept.
    pub(crate) fn new(
        app: &AppWindow,
        paths: &Paths,
        quit: Option<Quit>,
        start_repair: impl Fn(StoreKind) -> Option<Repair> + 'static,
        told_of_start_over: impl Fn() + 'static,
    ) -> Self {
        Self::with_pause(
            app,
            paths,
            BETWEEN_DIALOGS,
            REPAIR_LOOK,
            quit,
            start_repair,
            told_of_start_over,
        )
    }

    fn with_pause(
        app: &AppWindow,
        paths: &Paths,
        between_dialogs: Duration,
        repair_look: Duration,
        quit: Option<Quit>,
        start_repair: impl Fn(StoreKind) -> Option<Repair> + 'static,
        told_of_start_over: impl Fn() + 'static,
    ) -> Self {
        let notice = Self {
            paths: paths.clone(),
            told: Rc::default(),
            between_dialogs,
            start_repair: Rc::new(start_repair),
            repair_looks: Rc::default(),
            repair_look,
            told_of_start_over: Rc::new(told_of_start_over),
        };
        let dialog = app.global::<StoreDamage>();
        dialog.set_kept_days(DAMAGED_FILE_KEPT_DAYS as i32);
        let (repairs, window) = (notice.clone(), app.as_weak());
        dialog.on_repair_chosen(move || {
            if let Some(app) = window.upgrade() {
                repairs.repair(&app);
            }
        });
        dialog.set_quits(quit.is_some());
        let (asked, window) = (paths.clone(), app.as_weak());
        dialog.on_start_over_chosen(move || {
            let Some(app) = window.upgrade() else {
                return;
            };
            let dialog = app.global::<StoreDamage>();
            // The launch that follows starts over, before a core has the
            // database open. This one goes on with it as it is.
            match flectar_mail_core::start_over::ask(&asked) {
                Ok(()) => match &quit {
                    Some(quit) => quit(&app),
                    None => dialog.set_start_over("asked".into()),
                },
                Err(error) => {
                    dialog.set_diagnostics(
                        format!(
                            "{}start_over=failed\nstart_over_error={error}\n",
                            dialog.get_diagnostics()
                        )
                        .into(),
                    );
                    dialog.set_start_over("failed".into());
                }
            }
        });
        let (next, window) = (notice.clone(), app.as_weak());
        dialog.on_closed(move || {
            // The next dialog is of a database nothing has repaired yet.
            if let Some(app) = window.upgrade() {
                let dialog = app.global::<StoreDamage>();
                // What a start over kept has been said, and is not said
                // again by the next launch.
                if dialog.get_start_over() == "done" {
                    (next.told_of_start_over)();
                }
                dialog.set_repair("".into());
                dialog.set_start_over("".into());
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
        dialog.set_start_over("".into());
        dialog.set_open(true);
    }

    /// Say how a start over ended, in the dialog, which the window shows
    /// once the launch is over: what it kept, as the new database says
    /// until that has been told, or what stopped the one this launch ran. A
    /// launch has told of no database yet, so the dialog is free, and what
    /// the core finds later waits behind it.
    pub(crate) fn started_over(&self, app: &AppWindow, outcome: &Result<MailStartOver, CoreError>) {
        let dialog = app.global::<StoreDamage>();
        let (how, lines) = start_over_outcome(outcome);
        if let Ok(MailStartOver::Done(kept)) = outcome {
            dialog.set_kept(kept_shown(kept));
        }
        dialog.set_store(StoreKind::Mail.to_string().into());
        dialog.set_diagnostics(
            format!(
                "{}{lines}",
                diagnostics(&self.paths, StoreKind::Mail, "none")
            )
            .into(),
        );
        dialog.set_repair("".into());
        dialog.set_start_over(how.into());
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

    // One window for the whole test binary, so the three walk through it in
    // turn.
    #[test]
    fn the_dialog_tells_of_each_damaged_database_once_and_repairs_it() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        each_damaged_database_is_told_of_once_in_a_dialog_of_its_own(&app);
        a_repair_says_how_far_it_has_got_and_how_it_ended(&app);
        a_start_over_is_asked_for_and_told_of(&app);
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
            None,
            |_| None,
            || {},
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
        let dialog = app.global::<StoreDamage>();
        // Not the number the dialog starts with, so the one it has from here
        // on is the one it was given.
        dialog.set_kept_days(0);
        let notice = StoreDamageNotice::with_pause(
            app,
            &Paths::for_tests(temp.path()),
            Duration::ZERO,
            Duration::from_millis(1),
            None,
            move |store| starts.start(store),
            || {},
        );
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
            None,
            |_| None,
            || {},
        );
        notice.tell(app, vec![(StoreKind::Mail, "malformed".into())]);
        dialog.invoke_repair_chosen();
        assert_eq!(dialog.get_repair(), "failed");
        dialog.set_open(false);
        dialog.invoke_closed();
    }

    /// What a start over kept, each count with a number of its own, so
    /// that no line can show another's. No damaged file is named.
    fn kept() -> MailKept {
        MailKept {
            accounts: 2,
            accounts_lost: 1,
            messages: 9,
            recovered: 5,
            unsent: 3,
            unsent_gone: 6,
            scheduled: 7,
            unreadable: 4,
            settings_reset: true,
            rules_off: 8,
            sync_off: true,
            agents_off: false,
            folder: "Recovered mail".into(),
            damaged_file: Default::default(),
        }
    }

    #[test]
    fn each_line_of_what_a_start_over_kept_follows_its_own_field() {
        let shown = kept_shown(&kept());
        assert_eq!(
            shown,
            StartOverKept {
                accounts_kept: true,
                accounts_lost: true,
                messages: 9,
                recovered: 5,
                unsent: 3,
                unsent_gone: 6,
                scheduled_elsewhere: true,
                unreadable: 4,
                settings_reset: true,
                rules_off: 8,
                sync_off: true,
                agents_off: false,
                folder: "Recovered mail".into(),
                damaged_file_days: 0,
            }
        );
        // Each line that is there or not, the other way round, by its own
        // field alone.
        let with = |change: fn(&mut MailKept)| {
            let mut kept = kept();
            change(&mut kept);
            kept_shown(&kept)
        };
        assert_eq!(
            with(|kept| kept.accounts = 0),
            StartOverKept {
                accounts_kept: false,
                ..shown.clone()
            }
        );
        assert_eq!(
            with(|kept| kept.accounts_lost = 0),
            StartOverKept {
                accounts_lost: false,
                ..shown.clone()
            }
        );
        assert_eq!(
            with(|kept| kept.settings_reset = false),
            StartOverKept {
                settings_reset: false,
                ..shown.clone()
            }
        );
        assert_eq!(
            with(|kept| kept.agents_off = true),
            StartOverKept {
                agents_off: true,
                ..shown.clone()
            }
        );
        // Flectar Mail Sync shares the sends that wait for a later time, so
        // another device may send one where it was on and one waited.
        assert_eq!(
            with(|kept| kept.sync_off = false),
            StartOverKept {
                sync_off: false,
                scheduled_elsewhere: false,
                ..shown.clone()
            }
        );
        assert_eq!(
            with(|kept| kept.scheduled = 0),
            StartOverKept {
                scheduled_elsewhere: false,
                ..shown.clone()
            }
        );
    }

    fn a_start_over_is_asked_for_and_told_of(app: &AppWindow) {
        let dialog = app.global::<StoreDamage>();
        let close = || {
            dialog.set_open(false);
            dialog.invoke_closed();
        };

        // Where the app cannot end itself, the dialog says what comes next,
        // and closing it leaves what was asked for.
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let notice = StoreDamageNotice::with_pause(
            app,
            &paths,
            Duration::ZERO,
            REPAIR_LOOK,
            None,
            |_| None,
            || {},
        );
        assert!(!dialog.get_quits());
        notice.tell(app, vec![(StoreKind::Mail, "malformed".into())]);
        assert_eq!(dialog.get_start_over(), "");
        assert!(!flectar_mail_core::start_over::asked(&paths));
        dialog.set_start_over("asking".into());
        dialog.invoke_start_over_chosen();
        assert_eq!(dialog.get_start_over(), "asked");
        assert!(flectar_mail_core::start_over::asked(&paths));
        close();
        assert_eq!(dialog.get_start_over(), "");
        assert!(flectar_mail_core::start_over::asked(&paths));

        // An ask that cannot be written says so, and the app does not end
        // for a start over that no launch would run: a file is where the
        // folder of the database would be.
        let temp = tempfile::tempdir().unwrap();
        let in_the_way = temp.path().join("profile");
        std::fs::write(&in_the_way, b"").unwrap();
        let paths = Paths::for_tests(&in_the_way);
        let quits = Rc::new(Cell::new(0));
        let counted = Rc::clone(&quits);
        let notice = StoreDamageNotice::with_pause(
            app,
            &paths,
            Duration::ZERO,
            REPAIR_LOOK,
            Some(Rc::new(move |_: &AppWindow| counted.set(counted.get() + 1))),
            |_| None,
            || {},
        );
        notice.tell(app, vec![(StoreKind::Mail, "malformed".into())]);
        dialog.set_start_over("asking".into());
        dialog.invoke_start_over_chosen();
        assert_eq!(dialog.get_start_over(), "failed");
        assert!(
            dialog
                .get_diagnostics()
                .contains("\nsqlite_error=malformed\nstart_over=failed\nstart_over_error=")
        );
        assert_eq!(quits.get(), 0);
        assert!(!flectar_mail_core::start_over::asked(&paths));
        close();
        assert_eq!(dialog.get_start_over(), "");

        // Where it can, it ends once the launch that follows is asked.
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let quits = Rc::new(Cell::new(0));
        let counted = Rc::clone(&quits);
        let told = Rc::new(Cell::new(0));
        let tellings = Rc::clone(&told);
        let notice = StoreDamageNotice::with_pause(
            app,
            &paths,
            Duration::ZERO,
            REPAIR_LOOK,
            Some(Rc::new(move |_: &AppWindow| counted.set(counted.get() + 1))),
            |_| None,
            move || tellings.set(tellings.get() + 1),
        );
        assert!(dialog.get_quits());
        notice.tell(app, vec![(StoreKind::Mail, "malformed".into())]);
        dialog.set_start_over("asking".into());
        dialog.invoke_start_over_chosen();
        assert_eq!(quits.get(), 1);
        assert!(flectar_mail_core::start_over::asked(&paths));
        close();
        assert_eq!(told.get(), 0);

        // A launch says what the start over kept, and a database found
        // damaged meanwhile waits behind that.
        notice.started_over(app, &Ok(MailStartOver::Done(kept())));
        assert!(dialog.get_open());
        assert_eq!(dialog.get_store(), "mail");
        assert_eq!(dialog.get_start_over(), "done");
        assert_eq!(dialog.get_repair(), "");
        // Line by line, as
        // `each_line_of_what_a_start_over_kept_follows_its_own_field` holds.
        assert_eq!(dialog.get_kept(), kept_shown(&kept()));
        assert_eq!(dialog.get_kept().messages, 9);
        assert!(
            dialog
                .get_diagnostics()
                .contains("\nsqlite_error=none\nstart_over=done\n")
        );
        assert!(
            dialog
                .get_diagnostics()
                .ends_with("\nstart_over_sync_off=true\n")
        );
        notice.tell(app, vec![(StoreKind::Calendar, "no database".into())]);
        assert_eq!(dialog.get_store(), "mail");
        // It is told once it is closed, and no sooner: a launch that ends
        // before that leaves it to the next one.
        assert_eq!(told.get(), 0);
        close();
        assert_eq!(told.get(), 1);
        slint::platform::update_timers_and_animations();
        assert!(dialog.get_open());
        assert_eq!(dialog.get_store(), "calendar");
        assert_eq!(dialog.get_start_over(), "");
        close();

        // One that something stopped says what did, and kept nothing to
        // tell of.
        notice.started_over(app, &Ok(MailStartOver::NoRoom));
        assert!(dialog.get_open());
        assert_eq!(dialog.get_start_over(), "no-room");
        assert!(dialog.get_diagnostics().ends_with("\nstart_over=no-room\n"));
        close();
        assert_eq!(dialog.get_start_over(), "");
        assert_eq!(told.get(), 1);
    }

    #[test]
    fn the_damaged_file_is_said_to_stay_for_as_long_as_it_does() {
        let temp = tempfile::tempdir().unwrap();
        let damaged = temp.path().join("mail.db.damaged");
        let kept = MailKept {
            damaged_file: damaged.clone(),
            ..kept()
        };
        // It is gone, as after the removal of an account.
        assert_eq!(kept_shown(&kept).damaged_file_days, 0);
        std::fs::write(&damaged, b"").unwrap();
        assert_eq!(kept_shown(&kept).damaged_file_days, 14);
        // None is named while a removal waits for a launch that can end it.
        let unnamed = MailKept {
            damaged_file: Default::default(),
            ..kept
        };
        assert_eq!(kept_shown(&unnamed).damaged_file_days, 0);
    }

    #[test]
    fn a_start_overs_end_has_a_name_and_diagnostics() {
        let name = |outcome| start_over_outcome(&outcome);
        assert_eq!(
            name(Ok(MailStartOver::Done(kept()))),
            (
                "done",
                "start_over=done\nstart_over_accounts=2\nstart_over_accounts_lost=1\nstart_over_messages=9\nstart_over_recovered=5\nstart_over_unsent=3\nstart_over_unsent_gone=6\nstart_over_scheduled=7\nstart_over_unreadable=4\nstart_over_settings_reset=true\nstart_over_rules_off=8\nstart_over_agents_off=false\nstart_over_sync_off=true\n"
                    .to_string()
            )
        );
        // The two of the three that are the same there, told apart.
        let lines = name(Ok(MailStartOver::Done(MailKept {
            settings_reset: false,
            ..kept()
        })))
        .1;
        assert!(lines.ends_with(
            "\nstart_over_settings_reset=false\nstart_over_rules_off=8\nstart_over_agents_off=false\nstart_over_sync_off=true\n"
        ));
        assert_eq!(
            name(Ok(MailStartOver::InUse)),
            ("in-use", "start_over=in-use\n".to_string())
        );
        assert_eq!(
            name(Ok(MailStartOver::NoRoom)),
            ("no-room", "start_over=no-room\n".to_string())
        );
        assert_eq!(
            name(Err(CoreError::Other("short write".into()))),
            (
                "failed",
                "start_over=failed\nstart_over_error=short write\n".to_string()
            )
        );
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
