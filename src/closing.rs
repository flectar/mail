//! The work the app does as it closes, however it ends.
//!
//! `run` has it done once its event loop has ended. On macOS the app can end
//! without that: Quit in the menu bar, Command-Q, Quit in the Dock and
//! logging out have AppKit end the process itself, and nothing after the
//! event loop runs (#1277). AppKit tells the app first, which is where
//! `terminate(_:)`'s documentation puts this work.
//!
//! Windows tells every top-level window as the session ends, and ends the
//! app once they have answered. On Linux the app is sent SIGTERM, which ends
//! a process that doesn't listen for it.

#[cfg(linux_desktop)]
use flectar_mail_core::tasks::SpawnTask as _;
use std::cell::RefCell;
use std::time::Duration;

/// How long messages still waiting out their undo delay may take to leave as
/// the app closes. Those that don't leave at the next start.
const SEND_LIMIT: Duration = Duration::from_secs(10);

/// How long the closing work may wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) enum Limit {
    /// For messages to leave, however long the work before that took.
    Sends(Duration),
    /// For all of it, as the system ends the app soon after.
    All(Duration),
}

impl Limit {
    /// How long any one part of the work may wait.
    pub(crate) fn longest(self) -> Duration {
        match self {
            Self::Sends(limit) | Self::All(limit) => limit,
        }
    }

    /// What is left for messages to leave after `spent` on the work before.
    pub(crate) fn for_sends(self, spent: Duration) -> Duration {
        match self {
            Self::Sends(limit) => limit,
            Self::All(limit) => limit.saturating_sub(spent),
        }
    }
}

type Work = Box<dyn FnOnce(Limit)>;

thread_local! {
    static WORK: RefCell<Option<Work>> = const { RefCell::new(None) };
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    static STAYS: RefCell<Option<Box<dyn Fn() -> bool>>> = const { RefCell::new(None) };
}

/// Have `stays` asked before AppKit or an installer on Windows ends the app,
/// which stays open while the answer is yes, as an app with an unsaved
/// document does.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn stay_open_while(stays: impl Fn() -> bool + 'static) {
    STAYS.set(Some(Box::new(stays)));
    #[cfg(target_os = "macos")]
    macos::ask_before_the_app_ends();
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn stays_open() -> bool {
    STAYS.with_borrow(|stays| stays.as_ref().is_some_and(|stays| stays()))
}

/// Have `work` done as the app closes, given how long it may wait.
/// It outlives the caller on macOS, so it holds the app's state weakly.
pub(crate) fn prepare(work: impl FnOnce(Limit) + 'static) {
    WORK.with(|slot| *slot.borrow_mut() = Some(Box::new(work)));
    #[cfg(target_os = "macos")]
    macos::finish_with_the_app();
    #[cfg(target_os = "windows")]
    windows::finish_with_the_session();
}

/// The app is closing: do the work, unless it is done.
pub(crate) fn finish() {
    finish_within(Limit::Sends(SEND_LIMIT));
}

fn finish_within(limit: Limit) {
    if let Some(work) = WORK.with(|slot| slot.borrow_mut().take()) {
        work(limit);
    }
}

/// Call `quit` on the window's thread when the system ends the app, as it does
/// when the person logs out or the computer shuts down.
#[cfg(linux_desktop)]
pub(crate) fn quit_when_told(
    runtime: &tokio::runtime::Handle,
    quit: impl FnOnce() + Send + 'static,
) {
    once_told(runtime, move || {
        let _ = slint::invoke_from_event_loop(quit);
    });
}

#[cfg(linux_desktop)]
fn once_told(runtime: &tokio::runtime::Handle, end: impl FnOnce() + Send + 'static) {
    use tokio::signal::unix::{SignalKind, signal};

    // Listening needs the runtime.
    let _runtime = runtime.enter();
    let mut told = match signal(SignalKind::terminate()) {
        Ok(told) => told,
        Err(error) => {
            tracing::warn!(%error, "the app can't tell when the session ends");
            return;
        }
    };
    runtime.spawn_task(async move {
        if told.recv().await.is_none() {
            return;
        }
        tracing::info!("told to end");
        end();
        // An app that hangs ends when it is told again, as it would if it
        // didn't listen. What was written is kept already.
        if told.recv().await.is_some() {
            std::process::exit(128 + libc::SIGTERM);
        }
    });
}

#[cfg(all(look_library, target_os = "macos"))]
pub(crate) use macos::as_appkit_ends_the_app;

#[cfg(target_os = "macos")]
mod macos {
    use block2::RcBlock;
    use objc2::runtime::{AnyObject, Sel};
    use objc2::{MainThreadMarker, sel};
    use objc2_app_kit::{
        NSApplication, NSApplicationTerminateReply, NSApplicationWillTerminateNotification,
    };
    use objc2_foundation::{NSNotification, NSNotificationCenter};
    use std::ptr::NonNull;

    pub(super) fn ask_before_the_app_ends() {
        extern "C-unwind" fn should_terminate(
            _delegate: *mut AnyObject,
            _selector: Sel,
            _app: *mut AnyObject,
        ) -> NSApplicationTerminateReply {
            if super::stays_open() {
                NSApplicationTerminateReply::TerminateCancel
            } else {
                NSApplicationTerminateReply::TerminateNow
            }
        }

        let Some(main_thread) = MainThreadMarker::new() else {
            return;
        };
        // SAFETY: AppKit takes this reply for its question.
        unsafe {
            crate::platform::app_delegate::answer(
                main_thread,
                sel!(applicationShouldTerminate:),
                should_terminate,
            );
        }
    }

    /// Call `work` when AppKit is about to end the process.
    pub(crate) fn as_appkit_ends_the_app(work: impl Fn() + 'static) {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| work());
        // SAFETY: the name is AppKit's own constant. AppKit posts it on the
        // main thread, where the observer without a queue is called too.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillTerminateNotification),
                None,
                None,
                &block,
            )
        };
        // The observer lasts as long as the app.
        std::mem::forget(observer);
    }

    pub(super) fn finish_with_the_app() {
        as_appkit_ends_the_app(|| {
            // Messages may still have to leave, so the windows go first, as
            // the main window does when the app ends itself.
            if let Some(main_thread) = MainThreadMarker::new() {
                for window in NSApplication::sharedApplication(main_thread).windows() {
                    window.orderOut(None);
                }
            }
            super::finish();
        });
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::Limit;
    use std::cell::Cell;
    use std::ptr::{null, null_mut};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, ENDSESSION_CLOSEAPP, RegisterClassW, WM_CLOSE,
        WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    /// Windows gives an app five seconds to answer `WM_ENDSESSION`. What the
    /// closing work waits for gets three of them, which leaves time to save.
    const SESSION_LIMIT: Duration = Duration::from_secs(3);

    thread_local! {
        static LISTENER: Cell<HWND> = const { Cell::new(null_mut()) };
    }

    /// Do the closing work as the session ends, or when an installer has to
    /// replace the app. A hidden top-level window hears of both, as the app's
    /// own windows are gone while it sits in the tray.
    pub(super) fn finish_with_the_session() {
        if !LISTENER.get().is_null() {
            return;
        }
        // Released installers look for this name (platform/windows/installer.iss),
        // so it can't change.
        let class: Vec<u16> = "FlectarMailSession\0".encode_utf16().collect();
        // SAFETY: the class name is NUL-terminated and outlives both calls;
        // the window procedure lives for the whole process.
        let window = unsafe {
            let instance = GetModuleHandleW(null());
            let info = WNDCLASSW {
                lpfnWndProc: Some(listen),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                // SAFETY: an all-zero class is valid for the remaining fields.
                ..std::mem::zeroed()
            };
            // Fails only when the class exists, which creating the window
            // reports instead.
            RegisterClassW(&info);
            // A pop-up without a parent is top level, and without WS_VISIBLE
            // never shows; the tool window style keeps it off the taskbar.
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            )
        };
        if window.is_null() {
            tracing::warn!("the app can't tell when the session ends");
        }
        LISTENER.set(window);
    }

    /// `WM_QUERYENDSESSION` asks first. An installer gets no for an answer
    /// while something is unsaved that the app asks about before it quits. The
    /// end of the session is left to Windows' own answer, which agrees at
    /// once. The documentation has apps do the work only once `WM_ENDSESSION`
    /// comes.
    unsafe extern "system" fn listen(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            // The window lasts as long as the app, whatever closes the others.
            WM_CLOSE => 0,
            WM_QUERYENDSESSION
                if lparam & ENDSESSION_CLOSEAPP as LPARAM != 0 && super::stays_open() =>
            {
                0
            }
            // Zero says that the session goes on after all.
            WM_ENDSESSION if wparam != 0 => {
                // The process may end as soon as this returns.
                super::finish_within(Limit::All(SESSION_LIMIT));
                // An installer waits for the app to end by itself.
                let _ = slint::quit_event_loop();
                0
            }
            // SAFETY: forwarding the message as received.
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::RefCell;
        use std::rc::Rc;
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

        #[test]
        fn the_end_of_the_session_does_the_closing_work() {
            let done = Rc::new(RefCell::new(Vec::new()));
            let work = Rc::clone(&done);
            crate::closing::prepare(move |limit| work.borrow_mut().push(limit));
            let window = LISTENER.get();
            assert!(!window.is_null());
            // SAFETY: messages to a window of this thread, without pointers.
            let send = |message, wparam| unsafe { SendMessageW(window, message, wparam, 0) };
            assert_ne!(send(WM_QUERYENDSESSION, 0), 0, "it agrees");
            assert!(done.borrow().is_empty(), "nothing is done before it ends");
            // Another app refused, so the session goes on.
            send(WM_ENDSESSION, 0);
            assert!(done.borrow().is_empty());
            assert_eq!(send(WM_ENDSESSION, 1), 0);
            assert_eq!(*done.borrow(), [Limit::All(SESSION_LIMIT)]);
            // What follows as the event loop ends has nothing left to do.
            crate::closing::finish();
            assert_eq!(done.borrow().len(), 1);
        }

        #[test]
        fn an_installer_waits_for_unsaved_changes() {
            let unsaved = Rc::new(Cell::new(true));
            let asked = Rc::clone(&unsaved);
            crate::closing::prepare(|_| {});
            crate::closing::stay_open_while(move || asked.get());
            // SAFETY: a message to a window of this thread, without pointers.
            let ask = |from| unsafe { SendMessageW(LISTENER.get(), WM_QUERYENDSESSION, 0, from) };
            let installer = ENDSESSION_CLOSEAPP as LPARAM;
            assert_eq!(ask(installer), 0);
            assert_ne!(ask(0), 0, "the session ends whatever is open");
            unsaved.set(false);
            assert_ne!(ask(installer), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn the_closing_work_is_done_once_with_the_time_it_has() {
        finish();
        let done = Rc::new(RefCell::new(Vec::new()));
        let limits = Rc::clone(&done);
        WORK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |limit| limits.borrow_mut().push(limit)));
        });
        // What the end of the session does first isn't done again as the
        // event loop ends after it.
        let short = Limit::All(Duration::from_secs(3));
        finish_within(short);
        finish();
        assert_eq!(*done.borrow(), [short]);
    }

    /// Windows ends the app soon after it was told, so waits that follow each
    /// other share its limit. Nothing else ends it before it is done.
    #[test]
    fn messages_leave_in_what_is_left_as_the_session_ends() {
        let (three, ten) = (Duration::from_secs(3), Duration::from_secs(10));
        let two = Duration::from_secs(2);
        assert_eq!(Limit::All(three).for_sends(two), Duration::from_secs(1));
        assert_eq!(Limit::All(three).for_sends(ten), Duration::ZERO);
        assert_eq!(Limit::Sends(ten).for_sends(two), ten);
    }

    #[cfg(linux_desktop)]
    #[test]
    fn the_app_ends_by_itself_when_it_is_told_to() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (told, ended) = std::sync::mpsc::channel();
        once_told(runtime.handle(), move || told.send(()).unwrap());
        assert!(ended.try_recv().is_err());
        // SAFETY: a signal to this process, which listens for it. Without
        // that, it would end here.
        assert_eq!(unsafe { libc::kill(libc::getpid(), libc::SIGTERM) }, 0);
        ended.recv_timeout(Duration::from_secs(10)).unwrap();
    }
}
