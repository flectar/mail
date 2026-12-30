//! Microsoft IMAP accounts can keep reading over IMAP when SMTP AUTH is
//! disabled. Adapted from Nick Gluschenko's consent flow in nickalie/mail.
use super::*;
use flectar_mail_core::{SendPermission, SendPermissionRequest};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Request {
    account_id: i64,
    permission: SendPermission,
}

/// The core owns the queue. An action can disappear while a browser or
/// another notice is open, including after a cancellation on another device.
pub(crate) fn set_permissions(app: &AppWindow, requests: Vec<SendPermissionRequest>) {
    with_undo(|undo| {
        let ids = requests.iter().map(|r| r.action_id).collect::<Vec<_>>();
        let mut asking = undo.asking.borrow_mut();
        asking.clear();
        for r in requests {
            asking.insert(
                r.action_id,
                Request {
                    account_id: r.account_id,
                    permission: r.permission,
                },
            );
        }
        for (action_id, draft_id) in composer::hand_over_sends(&ids) {
            undo.pending.borrow_mut().push(Pending {
                action_id,
                draft_id,
                own: None,
                _files: None,
                undone: false,
                needs_permission: None,
                awake: Awake::default(),
            });
        }
        for pending in undo.pending.borrow_mut().iter_mut() {
            if let Some(request) = asking.get(&pending.action_id) {
                pending.needs_permission = Some(*request);
                pending.awake.release();
            }
        }
        let shown = undo.shown.borrow().clone();
        let still_waiting = matches!(shown, Some(Shown::Permission(request)) if asking.values().any(|r| *r == request));
        let empty = asking.is_empty();
        drop(asking);
        if still_waiting || undo.consenting.get().is_some() {
            return;
        }
        if matches!(shown, Some(Shown::Permission(_))) {
            undo.hide_notice();
        } else if !empty {
            undo.ask_again(app);
        }
    });
}

impl Undo {
    fn waiting(&self, request: Request) -> bool {
        self.asking.borrow().values().any(|r| *r == request)
    }

    fn mailbox(&self, request: Request) -> String {
        self.state
            .borrow()
            .connected_accounts
            .iter()
            .find(|account| account.id == request.account_id)
            // The address is display text only. Let narrow notices break
            // between the local part and the domain.
            .map(|account| account.email.replace('@', "@\u{200b}"))
            .unwrap_or_default()
    }

    fn show_ask(self: &Rc<Self>, app: &AppWindow, request: Request) {
        let email = self.mailbox(request);
        let message = match request.permission {
            SendPermission::Send => UiMessage::detail(
                "Microsoft blocked SMTP for {}. Allow Flectar Mail to send queued messages through Microsoft Graph?",
                email,
            ),
            SendPermission::Upload => UiMessage::detail(
                "Large attachments from {} need a draft in Microsoft 365. Allow Flectar Mail to read, write and send mail?",
                email,
            ),
        };
        self.show(app, Shown::Permission(request), message, "allow-send", None);
    }

    /// The account in the browser always wins, independent of ordering.
    pub(super) fn ask_again(self: &Rc<Self>, app: &AppWindow) {
        if let Some(request) = self.consenting.get() {
            self.show_consenting(app, request);
        } else if let Some(request) = self.asking.borrow().values().next().copied() {
            self.show_ask(app, request);
        } else if let Some(moved) = self.moved.borrow().first().cloned() {
            let message = moved_message(&moved);
            self.show(app, Shown::Moved(moved), message, "", None);
        } else {
            if self.uncertain.get() {
                self.show_uncertain(app);
            }
            if self.refused.get() && self.shown.borrow().is_none() {
                self.show_refused(app);
            }
            if self.calendar_waiting.get() && self.shown.borrow().is_none() {
                let message = UiMessage::plain(
                    "Some calendar changes haven't been sent. Flectar Mail will try again when you turn on Calendar.",
                );
                self.show(app, Shown::CalendarWaiting, message, "", None);
            }
        }
    }

    fn show_consenting(self: &Rc<Self>, app: &AppWindow, request: Request) {
        self.show(
            app,
            Shown::Permission(request),
            UiMessage::detail(
                "Finish signing in to {} in your browser to send your queued mail.",
                self.mailbox(request),
            ),
            "cancel-allow",
            None,
        );
    }

    pub(super) fn stop_asking(self: &Rc<Self>, action_id: i64, request: Request) -> bool {
        self.asking.borrow_mut().remove(&action_id);
        let last = !self.waiting(request)
            && self.shown.borrow().as_ref() == Some(&Shown::Permission(request));
        if last {
            self.hide_notice();
        }
        last
    }

    pub(super) fn allow(self: &Rc<Self>, app: &AppWindow, request: Request) {
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        if !self.waiting(request) || self.consenting.get().is_some() {
            return;
        }
        if app.get_oauth_in_progress() || app.get_oauth_settings_saving() {
            self.show(app, Shown::Permission(request), UiMessage::plain(
                "Another browser authorization is already in progress; finish it or choose Cancel.",
            ), "allow-send", None);
            return;
        }

        // Reserve the shared browser before even the silent token check.
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        self.cancel_consent.replace(Some(cancel));
        self.consenting.set(Some(request));
        app.set_oauth_authorization_url("".into());
        app.set_oauth_browser_error(false);
        app.set_oauth_in_progress(true);
        self.show_consenting(app, request);
        let core = core.account_preferences_core();
        let weak = app.as_weak();
        let opener = self.opener.clone();
        self.runtime.spawn(async move {
            let browser_app = weak.clone();
            let consent = core.allow_sending_through_graph(
                request.account_id,
                request.permission,
                move |url| oauth_browser::begin(browser_app, url, opener),
            );
            // Cancel belongs to this request, including the time before
            // the browser opens. Never cancel a different sign-in.
            let result = tokio::select! {
                biased;
                _ = cancelled => Err("sign-in cancelled".to_owned()),
                result = consent => result.map_err(|error| error.to_string()),
            };
            let _ = weak.upgrade_in_event_loop(move |app| {
                with_undo(|undo| undo.allowed(&app, request, result));
            });
        });
    }

    fn allowed(self: &Rc<Self>, app: &AppWindow, request: Request, result: Result<(), String>) {
        if self.consenting.get() != Some(request) {
            return;
        }
        self.consenting.set(None);
        self.cancel_consent.take();
        app.set_oauth_in_progress(false);
        app.set_oauth_authorization_url("".into());
        app.set_oauth_browser_error(false);
        if let Err(error) = result {
            if !self.waiting(request) {
                self.hide_notice();
            } else if error.ends_with("sign-in cancelled") {
                self.show_ask(app, request);
            } else {
                self.show(app, Shown::Permission(request),
                    UiMessage::detail("Microsoft did not grant permission for {}. Try again or contact your administrator.", self.mailbox(request)),
                    "allow-send", None);
            }
            return;
        }
        self.asking.borrow_mut().retain(|_, key| *key != request);
        let mut watched = None;
        for pending in self.pending.borrow_mut().iter_mut() {
            if pending.needs_permission == Some(request) {
                pending.needs_permission = None;
                pending.awake.hold();
                watched = Some(Shown::Send {
                    action_id: pending.action_id,
                    draft_id: pending.draft_id,
                });
            }
        }
        if self.shown.borrow().as_ref() != Some(&Shown::Permission(request)) {
            return;
        }
        if let Some(shown) = watched {
            self.show(app, shown, UiMessage::plain("Sending message…"), "", None);
        } else {
            self.hide_notice();
        }
    }

    pub(super) fn cancel_allow(&self) {
        if let Some(cancel) = self.cancel_consent.take() {
            let _ = cancel.send(());
        }
    }

    pub(super) fn decline(self: &Rc<Self>, request: Request) {
        self.asking.borrow_mut().retain(|_, key| *key != request);
        self.hide_notice();
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        let core = core.account_preferences_core();
        let weak = self.app.clone();
        self.runtime.spawn(async move {
            if let Err(error) = core
                .decline_sending_through_graph(request.account_id, request.permission)
                .await
            {
                tracing::warn!(%error, "could not stop sends waiting for permission");
                if let Ok(requests) = core.waiting_send_permissions().await {
                    let _ = weak.upgrade_in_event_loop(move |app| set_permissions(&app, requests));
                }
            }
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    /// The notice stays with the user until they decide: it comes back after
    /// others, through a cancelled and a failed consent, and ends with the
    /// permission or with Close.
    #[test]
    fn the_notice_asks_until_the_user_decides() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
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
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        )));
        install(&app, &state, runtime.handle(), ExternalUrlOpener::default());
        let notice = app.global::<Notice>();
        let asks = || {
            assert!(notice.get_shown());
            assert_eq!(notice.get_action(), "allow-send");
        };

        let send = Request {
            account_id: 7,
            permission: SendPermission::Send,
        };
        let other = Request {
            account_id: 2,
            permission: SendPermission::Upload,
        };
        let waiting = |request: Request, action_id| SendPermissionRequest {
            action_id,
            account_id: request.account_id,
            permission: request.permission,
        };
        set_permissions(&app, vec![waiting(send, 5), waiting(send, 6)]);
        asks();
        assert!(notice.get_message().key.contains("Microsoft Graph"));
        with_undo(|undo| {
            assert!(!undo.stop_asking(5, send));
            assert!(undo.waiting(send));
            undo.consenting.set(Some(send));
            app.set_oauth_in_progress(true);
            undo.show_consenting(&app, send);
        });
        // A second account, including one sorted first, cannot take over
        // another account's active browser authorization.
        set_permissions(&app, vec![waiting(other, 1), waiting(send, 6)]);
        warn(&app, UiMessage::plain("This can no longer be undone."));
        notice.invoke_dismiss();
        assert_eq!(notice.get_action(), "cancel-allow");
        with_undo(|undo| {
            assert!(undo.shown.borrow().as_ref() == Some(&Shown::Permission(send)));
            undo.allowed(&app, other, Ok(()));
            assert!(app.get_oauth_in_progress());
            undo.allowed(&app, send, Err("auth failed: sign-in cancelled".into()));
            assert!(!app.get_oauth_in_progress());
            asks();
            undo.consenting.set(Some(send));
            undo.allowed(&app, send, Err("no browser".into()));
            asks();
            assert!(notice.get_message().key.contains("did not grant"));
            undo.consenting.set(Some(send));
            undo.allowed(&app, send, Ok(()));
        });
        asks();
        assert!(notice.get_message().key.contains("read, write and send"));
        notice.invoke_dismiss();
        assert!(!notice.get_shown());
        with_undo(|undo| assert!(undo.asking.borrow().is_empty()));
    }
}
