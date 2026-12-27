//! Keep the redirect listener alive when a desktop browser cannot be launched.
use super::*;

pub(super) fn begin(
    app: slint::Weak<AppWindow>,
    url: String,
    opener: ExternalUrlOpener,
) -> Result<(), String> {
    let link = url.clone();
    app.upgrade_in_event_loop(move |app| {
        if app.get_oauth_in_progress() {
            app.set_oauth_authorization_url(link.into());
            app.set_oauth_browser_error(false);
        }
    })
    .map_err(|e| e.to_string())?;
    launch(app, url, opener);
    Ok(())
}

/// The `message` for a sign-in that `error` ended, and the same one where the
/// person looks for the account, until it is no news any more. The status
/// line is at the top of the page and soon says something else. It is enough
/// for a sign-in that the person cancelled.
pub(super) fn failed(
    app: &slint::Weak<AppWindow>,
    account_id: Option<i32>,
    error: &str,
    message: impl FnOnce(&str) -> UiMessage,
) -> UiMessage {
    // `message` says that much already.
    let reason = ["auth failed: ", "caldav error: "]
        .into_iter()
        .find_map(|kind| error.strip_prefix(kind))
        .unwrap_or(error);
    let message = message(reason);
    if !error.ends_with("sign-in cancelled") && !error.ends_with("sign-in was cancelled") {
        let shown = message.clone();
        let _ = app.upgrade_in_event_loop(move |app| app.set_sign_in_failed(account_id, shown));
    }
    message
}

/// The browser came back with the answer to a sign-in, but the system had ended
/// the app that waited for it. A host calls this from any thread, before the
/// window is there as well.
pub fn sign_in_cut_off() {
    crate::notifications::sign_in_cut_off();
}

/// Tell of that sign-in where the app opens, and beside the accounts.
pub(super) fn cut_off(app: &AppWindow) {
    let message = UiMessage::detail(
        "OAuth failed: {}",
        "the app was closed while the browser was open; sign in again",
    );
    app.set_sync_status(message.clone());
    app.set_sign_in_failed(None, message.clone());
    undo::warn(app, message);
}

/// The mail is there. The start screen shows the status line alone, so what it
/// says of a sign-in that was cut off stays.
pub(super) fn data_ready(app: &AppWindow) {
    if app.get_sign_in_failure().key.is_empty() {
        app.set_sync_status(UiMessage::plain("Local data ready."));
    }
}

/// The accounts changed from `before` to what the window has now. A failed
/// sign-in is no news once its account was checked and works, says something
/// newer or is gone, and the next account may get the number of the one that
/// went.
pub(super) fn accounts_changed(app: &AppWindow, before: &[AccountRow]) {
    if app.get_sign_in_failure().key.is_empty() {
        return;
    }
    let failed = app.get_sign_in_failure_account();
    let now = connected_account_rows(app);
    let stands = if failed < 0 {
        // The calendar of a new account may be what failed.
        before
            .iter()
            .all(|account| now.iter().any(|other| other.id == account.id))
    } else {
        let of_failed = |account: &&AccountRow| account.id == failed;
        let earlier = before.iter().find(of_failed);
        now.iter().find(of_failed).is_some_and(|account| {
            // Each check tries the old sign-in once more.
            (matches!(account.status.as_str(), "needs_reauth" | "syncing")
                || earlier.is_some_and(|earlier| earlier.status == account.status))
                && (account.sync_error.is_empty()
                    || earlier.is_some_and(|earlier| earlier.sync_error == account.sync_error))
        })
    };
    if !stands {
        forget_failure(app);
    }
}

/// A check of the account ended well, and it rests. Most checks are over before
/// the account shows them, so nothing else in its row says that it works.
pub(super) fn account_checked(app: &AppWindow, account_id: i64) {
    if !app.get_sign_in_failure().key.is_empty()
        && i64::from(app.get_sign_in_failure_account()) == account_id
    {
        forget_failure(app);
    }
}

/// An account was added without the browser, maybe the one whose sign-in
/// failed there.
pub(super) fn account_added(app: &AppWindow) {
    if app.get_sign_in_failure_account() < 0 {
        forget_failure(app);
    }
}

fn forget_failure(app: &AppWindow) {
    if app.get_sync_message() == app.get_sign_in_failure() {
        app.set_sync_status(UiMessage::EMPTY);
    }
    app.set_sign_in_failed(None, UiMessage::EMPTY);
}

fn launch(app: slint::Weak<AppWindow>, url: String, opener: ExternalUrlOpener) {
    std::thread::spawn(move || {
        let failed = opener.open_authorization(&url).is_err();
        let _ = app.upgrade_in_event_loop(move |app| {
            if app.get_oauth_in_progress() && app.get_oauth_authorization_url().as_str() == url {
                app.set_oauth_browser_error(failed);
            }
        });
    });
}

pub(super) fn register(
    app: &AppWindow,
    redirects: flectar_mail_core::oauth::redirect::OAuthRedirectBrokerHandle,
    opener: ExternalUrlOpener,
) {
    let weak = app.as_weak();
    app.on_retry_oauth_browser(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let url = app.get_oauth_authorization_url().to_string();
        if app.get_oauth_in_progress() && !url.is_empty() {
            launch(app.as_weak(), url, opener.clone());
        }
    });
    let weak = app.as_weak();
    app.on_copy_oauth_link(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if app.get_oauth_in_progress() && !app.get_oauth_authorization_url().is_empty() {
            app.invoke_copy_oauth_authorization_url();
        }
    });
    let weak = app.as_weak();
    app.on_submit_oauth_redirect(move |uri| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if !app.get_oauth_in_progress() {
            return;
        }
        match redirects.submit_redirect(uri.as_str()) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Finishing browser sign-in…")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not use that browser address: {}",
                error,
            )),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    };
    struct Headless(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
        fn set_clipboard_text(&self, text: &str, _: slint::platform::Clipboard) {
            *self.1.borrow_mut() = text.to_owned();
        }
    }
    fn account(id: i32, status: &str, sync_error: &str) -> AccountRow {
        AccountRow {
            id,
            email: format!("account-{id}@example.test").into(),
            status: status.into(),
            sync_error: sync_error.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_log_says_how_an_android_answer_went_astray() {
        use flectar_mail_core::oauth::redirect::AppRedirects;
        for in_full in [false, true] {
            let folder = tempfile::tempdir().unwrap();
            let (terminal, file) = crate::app_log::tests::logged(None, in_full, || {
                let redirects = AppRedirects::new(folder.path().join("pending.json"));
                let address = "msauth://com.flectar.mail/a%2Fb%3D";
                let session = redirects.begin(address.into(), "s3cret").unwrap();
                redirects
                    .deliver("msauth://com.flectar.mail/else?code=c0de&state=s3cret")
                    .unwrap();
                let error = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap()
                    .block_on(session.wait(std::time::Duration::from_secs(5)))
                    .unwrap_err();
                tracing::warn!(%error, "signing in failed");
            });
            for log in [terminal, file] {
                for said in [
                    "same_scheme=true same_host=true path_bytes=5 expected_path_bytes=9",
                    "came back to an unexpected address",
                ] {
                    assert!(log.contains(said), "{said}: {log}");
                }
                for held in ["c0de", "s3cret", "else", "msauth", "a%2F"] {
                    assert!(!log.contains(held), "{held}: {log}");
                }
            }
        }
    }

    #[test]
    fn a_failed_sign_in_goes_away_with_its_reason() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window, Rc::default()))).unwrap();
        let app = AppWindow::new().unwrap();
        let fail = |account_id| {
            let message = UiMessage::detail("Reconnection failed: {}", "no answer");
            app.set_sync_status(message.clone());
            app.set_sign_in_failed(account_id, message);
        };
        let shown = || !app.get_sign_in_failure().key.is_empty();
        let refused = || account(1, "needs_reauth", "");
        let accounts = |rows| apply_connected_account_rows(&app, rows);

        // An account added by password afterwards.
        accounts(vec![refused()]);
        fail(None);
        accounts(vec![refused()]);
        assert!(shown());
        account_added(&app);
        assert!(!shown());
        assert!(app.get_sync_message().key.is_empty());

        // The account goes, and the next one gets its number.
        fail(Some(1));
        account_added(&app);
        assert!(shown(), "another account's line stays");
        accounts(vec![]);
        accounts(vec![refused()]);
        assert!(!shown());
        fail(None);
        accounts(vec![]);
        assert!(!shown());

        // It works again, or the server says something newer.
        accounts(vec![refused()]);
        for later in [
            account(1, "idle", ""),
            account(1, "offline", "no route"),
            account(1, "needs_reauth", "no longer shared"),
        ] {
            accounts(vec![refused()]);
            fail(Some(1));
            accounts(vec![account(1, "syncing", "")]);
            accounts(vec![refused()]);
            assert!(shown(), "a check that changed nothing");
            accounts(vec![later]);
            assert!(!shown());
        }

        // What it said before the sign-in failed is older.
        let shared = || account(1, "needs_reauth", "no longer shared");
        accounts(vec![shared()]);
        fail(Some(1));
        accounts(vec![shared()]);
        assert!(shown());

        // An account that works says it until its next check ends well.
        let works = || account(1, "idle", "");
        accounts(vec![works()]);
        fail(Some(1));
        accounts(vec![works()]);
        assert!(shown());
        accounts(vec![account(1, "syncing", "")]);
        assert!(shown());
        accounts(vec![works()]);
        assert!(!shown());

        // Also when the check was over before it showed.
        fail(Some(1));
        account_checked(&app, 2);
        assert!(shown(), "another account was checked");
        account_checked(&app, 1);
        assert!(!shown());
    }

    #[test]
    fn a_sign_in_that_was_cut_off_is_told_wherever_the_app_opens() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window, Rc::default()))).unwrap();
        let app = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let state = Rc::new(RefCell::new(InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
        )));
        undo::install(&app, &state, runtime.handle(), ExternalUrlOpener::default());
        data_ready(&app);
        assert_eq!(app.get_sync_message().key, "Local data ready.");
        cut_off(&app);
        data_ready(&app);
        let notice = app.global::<Notice>();
        assert!(notice.get_shown());
        for told in [
            notice.get_message(),
            app.get_sign_in_failure(),
            app.get_sync_message(),
        ] {
            assert_eq!(told.key, "OAuth failed: {}");
            assert!(told.argument.ends_with("sign in again"), "{}", told.argument);
        }
        assert_eq!(app.get_sign_in_failure_account(), -1);
    }

    #[test]
    fn onboarding_copies_and_retries_active_link_and_ignores_finished_sign_in() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clipboard = Rc::new(RefCell::new(String::new()));
        slint::platform::set_platform(Box::new(Headless(window.clone(), clipboard.clone())))
            .unwrap();
        let app = AppWindow::new().unwrap();
        let (opened, received) = std::sync::mpsc::channel();
        let opener = ExternalUrlOpener::new(move |url| {
            opened.send(url.to_owned()).unwrap();
            Err("test host unavailable".into())
        });
        register(
            &app,
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
            opener.clone(),
        );
        app.set_startup_ready(true);
        app.set_oauth_in_progress(true);
        app.set_oauth_authorization_url(
            "https://accounts.google.com/o/oauth2/v2/auth?state=test".into(),
        );
        app.window().set_size(slint::PhysicalSize::new(390, 640));
        app.show().unwrap();
        slint::platform::update_timers_and_animations();
        app.invoke_copy_oauth_link();
        assert_eq!(
            *clipboard.borrow(),
            app.get_oauth_authorization_url().as_str()
        );
        assert!(
            received.try_recv().is_err(),
            "copy must not launch a browser"
        );
        let url = app.get_oauth_authorization_url().to_string();
        launch(app.as_weak(), url.clone(), opener);
        assert_eq!(received.recv_timeout(Duration::from_secs(5)).unwrap(), url);
        app.invoke_retry_oauth_browser();
        assert_eq!(received.recv_timeout(Duration::from_secs(5)).unwrap(), url);
        app.set_oauth_in_progress(false);
        app.set_oauth_authorization_url("".into());
        *clipboard.borrow_mut() = "keep clipboard".into();
        app.invoke_copy_oauth_link();
        app.invoke_retry_oauth_browser();
        assert_eq!(*clipboard.borrow(), "keep clipboard");
        assert!(received.try_recv().is_err());
    }
}
