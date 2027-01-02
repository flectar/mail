//! Settings → General → System → Hide from screen sharing (#1577), which keeps
//! the app's windows out of screen sharing, recordings and screenshots.
//!
//! Windows has a display affinity for each window, which is set as the window
//! is about to show (src/window_chrome/windows.rs). Android has a flag for the
//! activity's window, which the activity sets as it is made
//! (FlectarActivity.java). Menus and dialogs are drawn inside these windows
//! and so are covered with them. Macs, Linux, iPhones and iPads have nothing
//! that works, so they don't get the switch. OpenHarmony has a privacy mode for
//! a window (`setWindowPrivacyMode`), which isn't built yet.

use crate::ui_message::UiMessage;
use crate::{AppWindow, ScreenSharing};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};

fn refused() -> UiMessage {
    UiMessage::plain("Flectar Mail couldn't be hidden from screen sharing.")
}

thread_local! {
    static APP: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
    static HIDDEN: Cell<bool> = const { Cell::new(false) };
    /// The saved choice has been read.
    static KNOWN: Cell<bool> = const { Cell::new(false) };
    /// The user knows that a window couldn't be hidden.
    static TOLD: Cell<bool> = const { Cell::new(false) };
}

/// Whether this system can keep a window out of what others see.
fn offered() -> bool {
    #[cfg(all(test, desktop))]
    if let Some(offered) = tests::OFFERED.get() {
        return offered;
    }
    crate::platform::HIDES_WINDOWS
}

/// Whether windows are made hidden from screen sharing.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn hidden() -> bool {
    HIDDEN.get()
}

/// Take the saved choice before the first window is made. `None` is one that
/// couldn't be read. The windows are hidden until it can, as the mail list of
/// the last time shows before that.
pub(crate) fn prepare(saved: Option<bool>) {
    HIDDEN.set(offered() && saved.unwrap_or(true));
    KNOWN.set(saved.is_some());
    // Android's activity has kept the choice itself.
    if saved.is_some() && offered() {
        system::hide(HIDDEN.get(), true);
    }
}

/// The launch failed, so the choice stays unknown and no mail shows. People
/// send pictures of that screen when they ask for help. The choice Android's
/// activity keeps for the next start stays as it is.
pub(crate) fn launch_failed() {
    if !KNOWN.get() && HIDDEN.replace(false) {
        system::hide(false, false);
    }
}

pub(crate) fn register(app: &AppWindow) {
    APP.set(Some(app.as_weak()));
    let switch = app.global::<ScreenSharing>();
    switch.set_offered(offered());
    switch.set_hidden(HIDDEN.get());
}

/// Follow the saved choice.
pub(crate) fn apply(app: &AppWindow, hidden: bool) {
    let hidden = offered() && hidden;
    KNOWN.set(true);
    HIDDEN.set(hidden);
    show(app);
    if offered() && !system::hide(hidden, true) && hidden {
        window_refused();
    }
}

/// The switch, and the names of the messages' windows, which are their
/// subjects otherwise.
fn show(app: &AppWindow) {
    app.global::<ScreenSharing>().set_hidden(HIDDEN.get());
    #[cfg(desktop)]
    {
        crate::composer::appearance_changed(app);
        crate::reader_window::appearance_changed(app);
    }
}

/// Follow the switch. Returns whether the choice holds and is to be saved. If
/// the system refuses a window, none is hidden and the switch is off again.
pub(crate) fn choose(app: &AppWindow, hidden: bool) -> bool {
    HIDDEN.set(hidden);
    let holds = system::hide(hidden, true) || !hidden;
    if !holds {
        HIDDEN.set(false);
        system::hide(false, true);
        crate::undo::warn(app, refused());
    }
    TOLD.set(false);
    show(app);
    holds
}

/// The system refused to hide a window made while the choice is on. The choice
/// stays, and the user is told once.
pub(crate) fn window_refused() {
    if TOLD.replace(true) {
        return;
    }
    // The window isn't on the screen yet.
    slint::Timer::single_shot(std::time::Duration::ZERO, || {
        if let Some(app) = APP.with_borrow(|app| app.as_ref().and_then(slint::Weak::upgrade)) {
            crate::undo::warn(&app, refused());
        }
    });
}

/// Hides the windows there are, or shows them again, and has a system that
/// keeps the choice for the next start keep it too. Returns whether the system
/// took it for each window.
mod system {
    #[cfg(not(all(test, desktop)))]
    pub(super) use crate::platform::hide_from_screen_sharing as hide;

    #[cfg(all(test, desktop))]
    pub(super) fn hide(hidden: bool, keep: bool) -> bool {
        super::tests::ASKED.with_borrow_mut(|asked| asked.push((hidden, keep)));
        !(hidden && super::tests::REFUSES.get())
    }
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use crate::reader_window_tests::{Inbox, inbox, window};
    use crate::{ExternalUrlOpener, Notice, ReaderWindows};

    thread_local! {
        pub(super) static OFFERED: Cell<Option<bool>> = const { Cell::new(None) };
        pub(super) static REFUSES: Cell<bool> = const { Cell::new(false) };
        /// What the system was asked for, and whether it was to keep that.
        pub(super) static ASKED: RefCell<Vec<(bool, bool)>> = const { RefCell::new(Vec::new()) };
    }

    /// The app on a system that can hide windows.
    fn open_app() -> Inbox {
        OFFERED.set(Some(true));
        let inbox = inbox();
        let app = &inbox.app;
        let runtime = inbox.runtime.handle();
        crate::undo::install(app, &inbox.state, runtime, ExternalUrlOpener::default());
        register(app);
        inbox
    }

    fn shown(app: &AppWindow) -> bool {
        app.global::<ScreenSharing>().get_hidden()
    }

    fn told(app: &AppWindow) -> bool {
        let notice = app.global::<Notice>();
        notice.get_shown() && notice.get_message().key == refused().key()
    }

    #[test]
    fn of_the_desktops_only_windows_has_the_switch() {
        let inbox = open_app();
        OFFERED.set(None);
        register(&inbox.app);
        assert_eq!(
            inbox.app.global::<ScreenSharing>().get_offered(),
            cfg!(windows)
        );
    }

    #[test]
    fn a_choice_does_nothing_where_the_switch_is_missing() {
        let inbox = open_app();
        OFFERED.set(Some(false));
        prepare(Some(true));
        apply(&inbox.app, true);
        assert!(!hidden());
        assert!(!shown(&inbox.app));
        assert!(ASKED.take().is_empty());
    }

    #[test]
    fn the_saved_choice_counts_before_the_first_window() {
        OFFERED.set(Some(true));
        assert!(!hidden(), "off at first");
        prepare(Some(false));
        assert!(!hidden());
        prepare(Some(true));
        assert!(hidden());
        assert!(shown(&open_app().app));
    }

    #[test]
    fn a_choice_not_read_yet_hides_the_windows_until_it_is() {
        let inbox = open_app();
        prepare(None);
        assert!(hidden());
        apply(&inbox.app, false);
        assert!(!hidden());
        assert!(!shown(&inbox.app));
        assert_eq!(ASKED.take(), [(false, true)]);
    }

    #[test]
    fn a_failed_launch_shows_its_window_unless_the_choice_was_read() {
        OFFERED.set(Some(true));
        prepare(None);
        launch_failed();
        assert!(!hidden());
        assert_eq!(ASKED.take(), [(false, false)], "the kept choice stays");
        prepare(Some(true));
        launch_failed();
        assert!(hidden());
    }

    #[test]
    fn the_switch_turns_on_and_off() {
        let inbox = open_app();
        assert!(choose(&inbox.app, true));
        assert!(hidden() && shown(&inbox.app));
        assert!(choose(&inbox.app, false));
        assert!(!hidden() && !shown(&inbox.app));
        assert_eq!(ASKED.take(), [(true, true), (false, true)]);
        assert!(!told(&inbox.app));
    }

    #[test]
    fn a_messages_window_is_named_by_its_subject_only_while_it_shows() {
        let inbox = open_app();
        let app = &inbox.app;
        let rows = inbox.state.borrow().messages.clone();
        let subjects = [rows[0].subject.as_str(), rows[1].subject.as_str()];
        let windows = app.global::<ReaderWindows>();
        windows.invoke_open(rows[0].id);
        assert_eq!(window(1).get_name(), subjects[0]);
        assert!(choose(app, true));
        assert_eq!(window(1).get_name(), "Flectar Mail");
        windows.invoke_open(rows[1].id);
        assert_eq!(window(2).get_name(), "Flectar Mail");
        assert!(choose(app, false));
        assert_eq!([window(1).get_name(), window(2).get_name()], subjects);
    }

    #[test]
    fn the_switch_goes_back_when_the_system_refuses() {
        let inbox = open_app();
        REFUSES.set(true);
        // The switch shows what was pressed until it hears otherwise.
        inbox.app.global::<ScreenSharing>().set_hidden(true);
        assert!(!choose(&inbox.app, true));
        assert!(!hidden() && !shown(&inbox.app));
        let asked = [(true, true), (false, true)];
        assert_eq!(ASKED.take(), asked, "hidden windows show again");
        assert!(told(&inbox.app));
    }

    #[test]
    fn a_later_window_that_is_refused_is_told_once_and_keeps_the_choice() {
        let inbox = open_app();
        let app = &inbox.app;
        assert!(choose(app, true));
        let refused = || {
            window_refused();
            std::thread::sleep(std::time::Duration::from_millis(2));
            slint::platform::update_timers_and_animations();
        };
        refused();
        assert!(told(app));
        assert!(hidden() && shown(app));
        app.global::<Notice>().invoke_dismiss();
        assert!(!told(app));
        refused();
        assert!(!told(app));
    }
}
