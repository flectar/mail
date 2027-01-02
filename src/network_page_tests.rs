//! Settings → Network while the keyring stays closed.
use super::*;
use crate::mail_window_tests::{Event, Headless, WithEvents};
use flectar_mail_core::ProxyPassword;
use flectar_mail_core::accounts::credentials::{
    CredentialStore, DevelopmentFileCredentialStore, Slot,
};
use flectar_mail_core::error::{CoreError, Result as CoreResult};
use flectar_mail_core::net::proxy::{
    AccountProxy, ManualProxy, ProxyKind, ProxyMode, ProxySettings,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use std::sync::{Mutex, mpsc};

/// A keyring that asks before it gives a password, for as long as the test holds
/// the prompt, and then gives it, or stays closed without one.
struct Closed {
    store: DevelopmentFileCredentialStore,
    answers: Arc<Mutex<Answer>>,
}

/// How the keyring answers from now on.
struct Answer {
    prompt: Arc<Mutex<()>>,
    password: Option<String>,
    /// How often it was asked.
    asked: usize,
}

impl CredentialStore for Closed {
    fn store(&self, account: i64, slot: Slot, secret: &str) -> CoreResult<()> {
        self.store.store(account, slot, secret)
    }
    fn load(&self, account: i64, slot: Slot) -> CoreResult<String> {
        if slot != Slot::ProxyPassword {
            return self.store.load(account, slot);
        }
        let (prompt, password) = {
            let mut answer = self.answers.lock().unwrap();
            answer.asked += 1;
            (answer.prompt.clone(), answer.password.clone())
        };
        drop(prompt.lock().unwrap());
        password.ok_or_else(|| CoreError::CredentialStoreUnavailable("closed".into()))
    }
    fn delete(&self, account: i64, slot: Slot) -> CoreResult<()> {
        if slot == Slot::ProxyPassword {
            return Err(CoreError::CredentialStoreUnavailable("closed".into()));
        }
        self.store.delete(account, slot)
    }
    fn delete_all(&self, account: i64) -> CoreResult<()> {
        self.store.delete_all(account)
    }
}

/// The page shows the proxy that is saved without waiting for the keyring, and
/// saves nothing before that came in.
#[test]
fn a_closed_keyring_leaves_the_proxy_as_it_is() {
    let (events, waiting) = mpsc::channel::<Event>();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(WithEvents(Headless(window), events))).unwrap();
    let app = AppWindow::new().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let prompt = Arc::new(Mutex::new(()));
    let answers = Arc::new(Mutex::new(Answer {
        prompt: prompt.clone(),
        password: None,
        asked: 0,
    }));
    let store = Closed {
        store: DevelopmentFileCredentialStore::new(dir.path().join("credentials.json")),
        answers: answers.clone(),
    };
    let core = runtime
        .block_on(CoreMailSource::start(
            flectar_mail_core::config::Paths::for_tests(dir.path()),
            Arc::new(store),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        ))
        .unwrap();
    // It serves no server, so nothing here connects through it.
    let mut kept = ProxySettings {
        mode: ProxyMode::Manual,
        manual: ManualProxy {
            kind: ProxyKind::Http,
            host: "proxy.example".into(),
            port: 3128,
            user: "ana".into(),
            bypass: "*".into(),
        },
    };
    let files = core.file_core();
    runtime
        .block_on(files.set_network_settings(kept.clone(), ProxyPassword::Keep))
        .unwrap();
    let stored = || runtime.block_on(files.network_settings()).unwrap();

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
    crate::network::install(&app, &state, runtime.handle());
    let ui = app.global::<Network>();
    let until = |done: &dyn Fn() -> bool| {
        let begun = Instant::now();
        while !done() {
            assert!(
                begun.elapsed() < Duration::from_secs(20),
                "the page never came up to date"
            );
            if let Ok(event) = waiting.recv_timeout(Duration::from_millis(5)) {
                event();
            }
        }
    };

    let settle = || {
        while let Ok(event) = waiting.recv_timeout(Duration::from_millis(300)) {
            event();
        }
    };

    // Nothing came in yet.
    assert!(ui.get_loading());
    ui.invoke_choose_mode(1);
    ui.set_host("other.example".into());
    ui.set_port("1080".into());
    ui.invoke_save("".into());
    assert_eq!(ui.get_state(), "");
    assert!(waiting.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(stored(), kept);

    // The keyring still asks.
    let asks = prompt.lock().unwrap();
    ui.invoke_refresh();
    until(&|| !ui.get_loading());
    assert_eq!(ui.get_mode_index(), 2);
    assert_eq!(ui.get_kind_index(), 1);
    assert_eq!(ui.get_host(), "proxy.example");
    assert_eq!(ui.get_port(), "3128");
    assert_eq!(ui.get_user(), "ana");
    assert_eq!(ui.get_bypass(), "*");
    assert!(ui.get_password_unknown() && !ui.get_password_saved());

    // The user closed its prompt.
    ui.set_password_unknown(false);
    drop(asks);
    until(&|| ui.get_password_unknown());
    assert!(!ui.get_password_saved());

    ui.invoke_choose_mode(1);
    until(&|| ui.get_state() == "saved");
    kept.mode = ProxyMode::Direct;
    assert_eq!(stored(), kept);
    settle();

    // A mode is chosen while Save still waits for the keyring.
    let asks = prompt.lock().unwrap();
    ui.set_host("new.example".into());
    ui.invoke_save("".into());
    kept.mode = ProxyMode::Manual;
    kept.manual.host = "new.example".into();
    until(&|| stored() == kept);
    ui.invoke_choose_mode(0);
    kept.mode = ProxyMode::System;
    until(&|| stored().mode == ProxyMode::System);
    assert_eq!(stored(), kept);
    drop(asks);
    settle();
    assert_eq!(stored(), kept);
    assert_eq!(ui.get_mode_index(), 0);
    assert_eq!(ui.get_host(), "new.example");

    // An older answer comes after the newest one.
    let asks = prompt.lock().unwrap();
    let asked = {
        let mut answer = answers.lock().unwrap();
        answer.password = Some("removed since".into());
        answer.asked
    };
    ui.invoke_refresh();
    until(&|| answers.lock().unwrap().asked > asked);
    {
        let mut answer = answers.lock().unwrap();
        answer.prompt = Arc::default();
        answer.password = None;
    }
    ui.set_password_unknown(false);
    ui.invoke_refresh();
    until(&|| ui.get_password_unknown());
    drop(asks);
    settle();
    assert!(!ui.get_password_saved(), "an older answer counted");

    // A password that couldn't be removed is still there.
    let seeded = files.db.write(|conn| {
        conn.execute(
            "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
             VALUES (1,'fixture@example.test','generic','password','fixture','127.0.0.1',1,'127.0.0.1',1,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )?;
        Ok(())
    });
    runtime.block_on(seeded).unwrap();
    let own = AccountProxy::Own(kept.manual.clone());
    runtime
        .block_on(files.set_account_network(1, own, ProxyPassword::Keep))
        .unwrap();
    ui.invoke_refresh();
    settle();
    ui.invoke_edit_account(1);
    settle();
    assert!(ui.get_account_password_unknown());
    ui.set_account_password_unknown(false);
    ui.set_account_password_saved(true);
    ui.invoke_remove_account_password();
    until(&|| ui.get_account_state() == "failed");
    assert_eq!(ui.get_account_failure(), "keyring");
    until(&|| ui.get_account_password_unknown());

    // What is known of a translation service's key doesn't count for another.
    crate::translation::install(&app, &state, runtime.handle());
    let translation = app.global::<Translation>();
    translation.set_key_saved(true);
    translation.set_key_unknown(false);
    translation.invoke_choose_service(2);
    assert!(!translation.get_key_saved() && translation.get_key_unknown());
    settle();
}
