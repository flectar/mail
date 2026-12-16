//! Tells that SQLite called one of the app's databases damaged (#869,
//! ui/store-damage.slint): once for each while the app runs, and one dialog
//! at a time. The core recognises the damage on its database threads
//! (`flectar_mail_core::db`), whichever statement runs into it.

use super::*;
use flectar_mail_core::db::StoreKind;
use std::collections::VecDeque;

/// How long the window stays clear between two dialogs. The second is then a
/// dialog of its own, with its own default button and its own wait before it
/// takes a key or a click, and not the first with other words.
const BETWEEN_DIALOGS: Duration = Duration::from_millis(300);

/// The damaged databases the window told of, and the ones it still has to.
#[derive(Clone)]
pub(crate) struct StoreDamageNotice {
    paths: Paths,
    told: Rc<RefCell<Told>>,
    between_dialogs: Duration,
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
    pub(crate) fn new(app: &AppWindow, paths: &Paths) -> Self {
        Self::with_pause(app, paths, BETWEEN_DIALOGS)
    }

    fn with_pause(app: &AppWindow, paths: &Paths, between_dialogs: Duration) -> Self {
        let notice = Self {
            paths: paths.clone(),
            told: Rc::default(),
            between_dialogs,
        };
        let dialog = app.global::<StoreDamage>();
        let (next, window) = (notice.clone(), app.as_weak());
        dialog.on_closed(move || {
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
        dialog.set_open(true);
    }
}

/// What the launch failure screen says of a launch `store` stopped.
pub(crate) fn launch_message(store: StoreKind) -> UiMessage {
    // Each key is a literal in its own constructor, which the catalog check
    // (scripts/check-ui-message-catalog.sh) counts.
    match store {
        StoreKind::Mail => UiMessage::plain(
            "The mail database on this device is damaged. Mail on your mail servers is not affected. Copy the diagnostics for support.",
        ),
        StoreKind::Calendar => UiMessage::plain(
            "The calendar database on this device is damaged. Calendars on your servers are not affected. Copy the diagnostics for support.",
        ),
        StoreKind::Files => UiMessage::plain(
            "The files database on this device is damaged. Files on your servers are not affected. Copy the diagnostics for support.",
        ),
    }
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

    #[test]
    fn each_damaged_database_is_told_of_once_in_a_dialog_of_its_own() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        // No pause between two dialogs: the timer that shows the next one
        // is due at once.
        let notice =
            StoreDamageNotice::with_pause(&app, &Paths::for_tests(temp.path()), Duration::ZERO);
        let dialog = app.global::<StoreDamage>();
        assert!(!dialog.get_open());

        notice.tell(
            &app,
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
        notice.tell(&app, vec![(StoreKind::Mail, "malformed".into())]);
        // The dialog closes, and the window stays clear until the pause is
        // over. A database found meanwhile waits behind the one that waits.
        dialog.set_open(false);
        dialog.invoke_closed();
        notice.tell(&app, vec![(StoreKind::Files, "short".into())]);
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
        notice.tell(&app, vec![(StoreKind::Calendar, "no database".into())]);
        assert!(!dialog.get_open());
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
