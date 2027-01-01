//! The page that tells once after an update what is new.
//!
//! It opens by itself when the app opens over mail that an older version left
//! here, and never on a first start. Each opening of the window tries once,
//! and one that something else has a claim on, such as a mail link, a click
//! on a notification or a dialog, leaves the page to the next. About shows it
//! at any time.
//!
//! On a phone the app coming back to the front is an opening too, and a start
//! that nobody sees, as for a check for mail, is none.
//!
//! The points and the version they are about are in `ui/whats-new.slint`.

use super::*;
use semver::Version;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The version whose page was seen last on this device. In the data folder,
/// beside the window's other small files, and in no backup.
const FILE: &str = "whats-new.json";
/// How long after the window and the mail are there. A link or a click on a
/// notification can reach the app a moment after it started.
const AFTER_OPENING: Duration = Duration::from_millis(600);

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    seen: String,
}

/// What a start does about the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The page was seen, or is about a version that this build is before.
    Nothing,
    /// The app is new here, and so is all of it: the page counts as seen.
    FirstStart,
    /// It opens as soon as an opening of the window has room for it.
    Due,
}

fn step(running: &Version, page: &Version, seen: Option<&Version>, had_mail: bool) -> Step {
    if running < page || seen.is_some_and(|seen| seen >= page) {
        Step::Nothing
    } else if seen.is_none() && !had_mail {
        Step::FirstStart
    } else {
        Step::Due
    }
}

/// The version seen last. A file that can't be read counts as none.
fn seen(path: &Path) -> Option<Version> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(1024)
        .read_to_end(&mut bytes)
        .ok()?;
    let saved = serde_json::from_slice::<Saved>(&bytes)
        .map_err(|error| error.to_string())
        .and_then(|saved| Version::parse(&saved.seen).map_err(|error| error.to_string()));
    saved
        .inspect_err(|error| tracing::warn!(%error, "what's new: the saved version can't be read"))
        .ok()
}

fn save(path: &Path, seen: &Version) -> std::io::Result<()> {
    let folder = path.parent().ok_or(std::io::ErrorKind::NotFound)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    serde_json::to_writer(
        &mut file,
        &Saved {
            seen: seen.to_string(),
        },
    )?;
    file.write_all(b"\n")?;
    file.persist(path)?;
    Ok(())
}

struct Page {
    path: PathBuf,
    running: Version,
    version: Version,
    /// Whether there was mail here as this start opened its store. Unknown
    /// until then.
    had_mail: Option<bool>,
    /// Decided at the first look at the file.
    step: Option<Step>,
    /// The window opened for something: a link, what another app shares, a
    /// notification.
    for_something: bool,
}

impl Page {
    /// Take up the page if it is due and `room` has it. It counts as seen from
    /// then on, and where that can't be saved it doesn't open: it would come
    /// at every start.
    fn takes_place(&mut self, room: impl FnOnce() -> bool) -> bool {
        let Some(had_mail) = self.had_mail else {
            return false;
        };
        let step = *self.step.get_or_insert_with(|| {
            step(
                &self.running,
                &self.version,
                seen(&self.path).as_ref(),
                had_mail,
            )
        });
        let opens = match step {
            Step::Nothing => return false,
            Step::FirstStart => false,
            Step::Due if self.for_something || !room() => return false,
            Step::Due => true,
        };
        self.step = Some(Step::Nothing);
        match save(&self.path, &self.version) {
            Ok(()) => opens,
            Err(error) => {
                tracing::warn!(%error, "what's new: the seen version can't be saved");
                false
            }
        }
    }

    /// It opened and closed unread, so the next opening has it again.
    fn stays_due(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => self.step = Some(Step::Due),
            Err(error) => tracing::warn!(%error, "what's new: the seen version stays saved"),
        }
    }
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
    static OPENING: Timer = Timer::default();
    /// The window, for what the phone says without one.
    static WINDOW: RefCell<slint::Weak<AppWindow>> = RefCell::default();
}

/// Connect the page before the window's event loop runs. `for_something` says
/// that this start already has something to open.
pub(crate) fn install(app: &AppWindow, data_dir: &Path, for_something: bool) {
    let running = env!("CARGO_PKG_VERSION");
    install_as(app, running, data_dir.join(FILE), for_something);
}

pub(crate) fn install_as(app: &AppWindow, running: &str, path: PathBuf, for_something: bool) {
    let ui = app.global::<WhatsNew>();
    ui.set_system(crate::platform::system().into());
    ui.set_links_to_all_changes(crate::platform::may_name_other_systems());
    let page = ui.get_version();
    let app_weak = app.as_weak();
    ui.on_all_changes(move || {
        if let Some(app) = app_weak.upgrade() {
            app.invoke_open_email_link(release_page(&page).into());
        }
    });
    let (Ok(running), Ok(version)) = (Version::parse(running), Version::parse(&ui.get_version()))
    else {
        tracing::warn!("what's new: a version is not a semantic version");
        return;
    };
    ui.set_offered(running >= version);
    WINDOW.set(app.as_weak());
    PAGE.set(Some(Page {
        path,
        running,
        version,
        had_mail: None,
        step: None,
        for_something,
    }));
}

/// The mail store opened, with or without mail in it.
pub(crate) fn store_opened(app: &AppWindow, had_mail: bool) {
    PAGE.with_borrow_mut(|page| {
        if let Some(page) = page {
            page.had_mail.get_or_insert(had_mail);
        }
    });
    try_soon(app);
}

/// The window came up again after it was hidden, which is an opening of the
/// app like a start.
pub(crate) fn window_opened(app: &AppWindow) {
    PAGE.with_borrow_mut(|page| {
        if let Some(page) = page {
            page.for_something = false;
        }
    });
    try_soon(app);
}

/// Something came that the window opens for. The page leaves it the place, and
/// comes with the next opening if it wasn't there yet.
pub(crate) fn give_way(app: &AppWindow) {
    PAGE.with_borrow_mut(|page| {
        if let Some(page) = page {
            page.for_something = true;
        }
    });
    let ui = app.global::<WhatsNew>();
    if ui.get_open() && ui.get_by_itself() {
        ui.set_open(false);
        // It came and went before anybody could read it.
        if !ui.get_was_there() {
            PAGE.with_borrow_mut(|page| {
                if let Some(page) = page {
                    page.stays_due();
                }
            });
        }
    }
}

/// A phone's app came to the front. What it opens for can come just before
/// this or just after, and the page gives way to it either way.
#[cfg_attr(not(any(test, mobile)), allow(dead_code))]
pub(crate) fn app_came_back() {
    if let Some(app) = WINDOW.with_borrow(slint::Weak::upgrade) {
        try_soon(&app);
    }
}

/// A phone's app leaves the front, so that its next time there is an opening
/// of its own.
#[cfg_attr(not(any(test, mobile)), allow(dead_code))]
pub(crate) fn app_left_the_front() {
    PAGE.with_borrow_mut(|page| {
        if let Some(page) = page {
            page.for_something = false;
        }
    });
}

/// Look whether the page can open, a moment from now. Nothing runs once it is
/// settled, or while the store isn't open.
pub(crate) fn try_soon(app: &AppWindow) {
    let waits = PAGE.with_borrow(|page| {
        page.as_ref()
            .is_some_and(|page| page.had_mail.is_some() && page.step != Some(Step::Nothing))
    });
    if !waits {
        return;
    }
    let app = app.as_weak();
    OPENING.with(|timer| {
        timer.start(slint::TimerMode::SingleShot, AFTER_OPENING, move || {
            if let Some(app) = app.upgrade() {
                try_now(&app);
            }
        });
    });
}

/// Whether the user can see the app. A phone's system also starts it in the
/// background, window and all.
fn in_front() -> bool {
    #[cfg(background_checks)]
    {
        crate::platform::app_is_active()
    }
    #[cfg(not(background_checks))]
    {
        true
    }
}

fn try_now(app: &AppWindow) {
    try_in(app, in_front());
}

pub(crate) fn try_in(app: &AppWindow, in_front: bool) {
    let opens = PAGE.with_borrow_mut(|page| {
        page.as_mut()
            .is_some_and(|page| page.takes_place(|| in_front && has_room(app)))
    });
    if opens {
        let ui = app.global::<WhatsNew>();
        ui.set_was_there(false);
        ui.set_by_itself(true);
        ui.set_open(true);
    }
}

fn has_room(app: &AppWindow) -> bool {
    // Nobody sees it before the window's first frame. Another try follows it.
    #[cfg(desktop)]
    if crate::gpu_start::under_way() {
        return false;
    }
    app.window().is_visible()
        && !app.window().is_minimized()
        && app.get_room_for_whats_new()
        && !crate::popup_back::popup_open(app.window())
}

/// The release's own page, with every change.
fn release_page(version: &str) -> String {
    format!("https://github.com/flectar/mail/releases/tag/v{version}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BETA_2: &str = "0.1.0-beta.2";
    const BETA_3: &str = "0.1.0-beta.3";

    fn version(version: &str) -> Version {
        Version::parse(version).unwrap()
    }

    fn page(folder: &Path, running: &str, version: &str) -> Page {
        Page {
            path: folder.join(FILE),
            running: self::version(running),
            version: self::version(version),
            had_mail: None,
            step: None,
            for_something: false,
        }
    }

    /// Whether the page comes in a start of `running`, whose page is about
    /// `version`, over mail.
    fn comes(folder: &Path, running: &str, version: &str) -> bool {
        let mut page = page(folder, running, version);
        page.had_mail = Some(true);
        let comes = page.takes_place(|| true);
        assert!(!page.takes_place(|| true), "once in a start");
        comes
    }

    #[test]
    fn the_page_comes_once_after_an_update_to_its_version_or_a_later_one() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        // Before the release, a build still has the version before.
        assert!(!comes(folder, BETA_2, BETA_3));
        assert!(!folder.join(FILE).exists());
        assert!(comes(folder, BETA_3, BETA_3));
        assert!(!comes(folder, BETA_3, BETA_3));
        // A release without a page of its own still has the last one.
        assert!(!comes(folder, "0.1.0-beta.4", BETA_3));
        // Back to an older one and forward again.
        assert!(!comes(folder, BETA_2, BETA_3));
        assert!(!comes(folder, BETA_3, BETA_3));
        // The first version without "beta" comes after all of them, and the
        // tenth beta after the ninth.
        assert!(comes(folder, "0.1.0-beta.10", "0.1.0-beta.10"));
        assert!(comes(folder, "0.1.0", "0.1.0"));
        // An older version's own page isn't new again.
        assert!(!comes(folder, BETA_3, BETA_3));
        assert!(!comes(folder, "0.1.0", "0.1.0"));
    }

    #[test]
    fn a_release_that_was_skipped_leaves_its_page_to_the_next() {
        let folder = tempfile::tempdir().unwrap();
        assert!(comes(folder.path(), "0.1.0-beta.4", BETA_3));
        assert!(!comes(folder.path(), "0.1.0-beta.4", BETA_3));
    }

    #[test]
    fn a_first_start_has_no_page_and_nor_have_those_after_it() {
        let folder = tempfile::tempdir().unwrap();
        let mut first = page(folder.path(), BETA_3, BETA_3);
        assert!(!first.takes_place(|| true), "the store isn't open");
        assert!(!folder.path().join(FILE).exists());
        first.had_mail = Some(false);
        // Also when a link started the app.
        first.for_something = true;
        assert!(!first.takes_place(|| true));
        assert_eq!(seen(&folder.path().join(FILE)), Some(version(BETA_3)));
        // The account was added in that first start.
        assert!(!comes(folder.path(), BETA_3, BETA_3));
        // The next page comes, also where the accounts are gone by then.
        assert!(comes(folder.path(), "0.1.0", "0.1.0"));
    }

    #[test]
    fn a_damaged_file_counts_as_none_and_is_replaced() {
        for damaged in ["", "{", r#"{"seen":"beta"}"#, r#"{"seen":3}"#, "\u{1}\u{0}"] {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join(FILE);
            std::fs::write(&path, damaged).unwrap();
            assert!(comes(folder.path(), BETA_3, BETA_3), "{damaged:?}");
            assert_eq!(seen(&path), Some(version(BETA_3)));
            assert!(!comes(folder.path(), BETA_3, BETA_3), "{damaged:?}");
        }
    }

    #[test]
    fn without_a_place_to_save_it_the_page_stays_away() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing");
        assert!(!comes(&missing, BETA_3, BETA_3));
        assert!(!comes(&missing, BETA_3, BETA_3));
    }

    #[test]
    fn it_waits_for_an_opening_with_room() {
        let folder = tempfile::tempdir().unwrap();
        let mut page = page(folder.path(), BETA_3, BETA_3);
        page.had_mail = Some(true);
        page.for_something = true;
        assert!(!page.takes_place(|| true));
        page.for_something = false;
        assert!(!page.takes_place(|| false));
        assert!(!page.path.exists(), "it wasn't seen");
        assert!(page.takes_place(|| true));
        assert!(!page.takes_place(|| true));
    }

    #[test]
    fn all_changes_leads_to_the_release() {
        assert_eq!(
            release_page(BETA_3),
            "https://github.com/flectar/mail/releases/tag/v0.1.0-beta.3"
        );
    }

    /// The app's window with mail in it, and the file.
    fn started(inbox: &crate::reader_window_tests::Inbox, for_something: bool) -> PathBuf {
        let app = &inbox.app;
        let path = inbox._dir.path().join(FILE);
        app.global::<WhatsNew>().set_open(false);
        install_as(app, BETA_3, path.clone(), for_something);
        store_opened(app, app.get_has_mail());
        path
    }

    fn open(app: &AppWindow) -> bool {
        app.global::<WhatsNew>().get_open()
    }

    /// Hidden to the tray and brought back, as by a second start of the app.
    fn comes_back(app: &AppWindow) {
        app.hide().unwrap();
        window_controller::activate(app, None);
        assert!(app.window().is_visible());
    }

    #[test]
    fn an_ordinary_start_opens_it_once_after_a_moment() {
        let inbox = crate::reader_window_tests::inbox();
        let app = &inbox.app;
        app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
            AccountRow::default(),
        ])));
        app.show().unwrap();
        let path = started(&inbox, false);
        assert!(app.global::<WhatsNew>().get_offered());
        slint::platform::update_timers_and_animations();
        assert!(!open(app), "not at once");
        std::thread::sleep(AFTER_OPENING + Duration::from_millis(50));
        slint::platform::update_timers_and_animations();
        assert!(open(app));
        assert!(app.global::<WhatsNew>().get_by_itself());
        assert!(path.exists(), "it was seen as it came up");
        started(&inbox, false);
        try_now(app);
        assert!(!open(app), "the next start");
        comes_back(app);
        try_now(app);
        assert!(!open(app));

        // A build from before the release has no page to offer.
        std::fs::remove_file(&path).unwrap();
        install_as(app, BETA_2, path.clone(), false);
        store_opened(app, true);
        try_now(app);
        assert!(!open(app) && !app.global::<WhatsNew>().get_offered());
        app.hide().unwrap();
    }

    #[test]
    fn it_leaves_the_place_to_what_the_window_opens_for() {
        let inbox = crate::reader_window_tests::inbox();
        let app = &inbox.app;
        app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
            AccountRow::default(),
        ])));
        app.show().unwrap();
        type Comes = fn(&AppWindow);
        let link: Comes = |app| mailto_links::open(app, "launch", ["mailto:ann@example.com"]);
        let shared: Comes = |app| {
            mailto_links::open_from_share(
                app,
                Shared {
                    link: Some("mailto:bob@example.com".into()),
                    ..Default::default()
                },
            )
        };
        for (name, comes) in [("a link", link), ("shared content", shared)] {
            let path = started(&inbox, false);
            comes(app);
            try_now(app);
            assert!(!open(app), "{name}");
            assert!(!path.exists(), "{name}: it wasn't seen");
            comes_back(app);
            try_now(app);
            assert!(open(app), "the opening after {name}");
            // One that comes a moment after the page takes its place, and the
            // next opening has it again.
            comes(app);
            assert!(!open(app), "{name} over it");
            assert!(!path.exists(), "{name}: it wasn't read");
            comes_back(app);
            try_now(app);
            assert!(open(app) && path.exists(), "once more after {name}");
            // Later it was seen.
            app.global::<WhatsNew>().set_was_there(true);
            comes(app);
            assert!(!open(app) && path.exists(), "{name} over it later");
            comes_back(app);
            try_now(app);
            assert!(!open(app), "it was seen before {name}");
            // The page that was asked for in About stays.
            app.global::<WhatsNew>().set_by_itself(false);
            app.global::<WhatsNew>().set_open(true);
            comes(app);
            assert!(open(app));
            std::fs::remove_file(path).unwrap();
        }
        // A click on a notification started the app.
        started(&inbox, true);
        try_now(app);
        assert!(!open(app));
        comes_back(app);
        try_now(app);
        assert!(open(app));
        app.hide().unwrap();
    }

    #[test]
    fn a_start_that_nobody_sees_leaves_it_to_the_app_in_front() {
        let inbox = crate::reader_window_tests::inbox();
        let app = &inbox.app;
        app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
            AccountRow::default(),
        ])));
        app.show().unwrap();
        // The system started all of the app for a check for mail.
        let path = started(&inbox, false);
        try_in(app, false);
        assert!(!open(app));
        assert!(!path.exists(), "nobody saw it");
        try_in(app, true);
        assert!(open(app) && path.exists());
        app.hide().unwrap();
    }

    #[test]
    fn a_phone_has_it_as_the_app_comes_to_the_front_again() {
        let inbox = crate::reader_window_tests::inbox();
        let app = &inbox.app;
        app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
            AccountRow::default(),
        ])));
        app.show().unwrap();
        let a_moment = || {
            std::thread::sleep(AFTER_OPENING + Duration::from_millis(50));
            slint::platform::update_timers_and_animations();
        };
        // A notification started the app, and the system says so before or
        // after it says that the app is in front.
        let path = started(&inbox, true);
        app_came_back();
        a_moment();
        assert!(!open(app) && !path.exists());
        app_left_the_front();
        give_way(app);
        app_came_back();
        a_moment();
        assert!(!open(app) && !path.exists(), "another one");
        app_left_the_front();
        app_came_back();
        give_way(app);
        a_moment();
        assert!(!open(app) && !path.exists(), "a moment later");
        // Then somebody just opens it.
        app_left_the_front();
        app_came_back();
        a_moment();
        assert!(open(app) && path.exists());
        app.hide().unwrap();
    }

    #[test]
    fn it_waits_in_the_tray_and_behind_whatever_is_open() {
        let inbox = crate::reader_window_tests::inbox();
        let app = &inbox.app;
        app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
            AccountRow::default(),
        ])));
        // The start leaves the window hidden.
        let path = started(&inbox, false);
        try_now(app);
        assert!(!open(app) && !path.exists());
        window_controller::activate(app, None);
        try_now(app);
        assert!(open(app));

        type Set = fn(&AppWindow, bool);
        let in_the_way: [(&str, Set); 9] = [
            ("the store isn't open", |app, on| app.set_startup_ready(!on)),
            ("the damaged database", |app, on| {
                app.global::<StoreDamage>().set_open(on)
            }),
            ("a question", |app, on| {
                app.global::<LinkWarning>().set_open(on)
            }),
            ("a form", |app, on| {
                app.global::<MovePickerUi>().set_open(on)
            }),
            ("a message", |app, on| {
                app.global::<ComposerUi>().set_open(on)
            }),
            ("an event", |app, on| {
                app.set_active_view(if on { "calendar" } else { "mail" }.into());
                app.set_calendar_editor_open(on)
            }),
            ("the setup of an account", |app, on| {
                app.set_account_form_open(on)
            }),
            ("the setup of a sign-in", |app, on| {
                app.set_oauth_setup_open(on)
            }),
            ("no mail", |app, on| {
                app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
                    AccountRow::default();
                    usize::from(!on)
                ])))
            }),
        ];
        for (name, set) in in_the_way {
            std::fs::remove_file(&path).unwrap();
            started(&inbox, false);
            set(app, true);
            try_now(app);
            assert!(!open(app), "{name}");
            assert!(!path.exists(), "{name}: it wasn't seen");
            set(app, false);
            comes_back(app);
            try_now(app);
            assert!(open(app), "the opening after {name}");
        }
        app.hide().unwrap();
    }
}
