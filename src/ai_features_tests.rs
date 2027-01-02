//! Settings → AI while the keyring stays closed.
use super::*;
use crate::mail_window_tests::{Event, Headless, WithEvents};
use flectar_mail_core::accounts::credentials::{
    CredentialStore, DevelopmentFileCredentialStore, Slot,
};
use flectar_mail_core::error::{CoreError, Result as CoreResult};
use flectar_mail_core::models::{AiPrompt, AiSettings};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use std::sync::{Mutex, mpsc};

/// A keyring that asks before it gives the key, for as long as the test holds
/// the prompt, and then gives it, or stays closed without one.
struct Closed {
    store: DevelopmentFileCredentialStore,
    answers: Arc<Mutex<Answer>>,
}

/// How the keyring answers from now on.
struct Answer {
    prompt: Arc<Mutex<()>>,
    key: Option<String>,
    /// How often it was asked.
    asked: usize,
}

impl CredentialStore for Closed {
    fn store(&self, account: i64, slot: Slot, secret: &str) -> CoreResult<()> {
        self.store.store(account, slot, secret)
    }
    fn load(&self, account: i64, slot: Slot) -> CoreResult<String> {
        if slot != Slot::AiApiKey {
            return self.store.load(account, slot);
        }
        let (prompt, key) = {
            let mut answer = self.answers.lock().unwrap();
            answer.asked += 1;
            (answer.prompt.clone(), answer.key.clone())
        };
        drop(prompt.lock().unwrap());
        key.ok_or_else(|| CoreError::CredentialStoreUnavailable("closed".into()))
    }
    fn delete(&self, account: i64, slot: Slot) -> CoreResult<()> {
        self.store.delete(account, slot)
    }
    fn delete_all(&self, account: i64) -> CoreResult<()> {
        self.store.delete_all(account)
    }
}

/// The page shows what is saved without waiting for the keyring, and saves
/// nothing before that came in.
#[test]
fn a_closed_keyring_leaves_the_ai_settings_as_they_are() {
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
        key: None,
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
    let saved = AiSettings {
        url: "http://localhost:1/v1".into(),
        model: "small".into(),
        prompts: vec![AiPrompt {
            name: "Shorter".into(),
            instruction: "Make it shorter.".into(),
        }],
    };
    let files = core.file_core();
    runtime.block_on(async {
        let (url, model) = (saved.url.clone(), saved.model.clone());
        files.set_ai_server(url, model).await.unwrap();
        files.set_ai_prompts(saved.prompts.clone()).await.unwrap();
    });
    let kept = || runtime.block_on(files.ai_settings()).unwrap();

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
    crate::ai_features::install(&app, &state, runtime.handle());
    let ui = app.global::<Ai>();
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

    // Nothing came in yet.
    assert!(ui.get_loading());
    ui.invoke_save_prompts();
    ui.set_url("http://localhost:2/v1".into());
    ui.set_model("other".into());
    ui.invoke_save("".into());
    assert_eq!(ui.get_state(), "");
    assert!(waiting.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(kept(), saved);

    // The keyring still asks.
    let asks = prompt.lock().unwrap();
    crate::ai_features::core_ready();
    until(&|| !ui.get_loading());
    assert_eq!(ui.get_url(), saved.url);
    assert_eq!(ui.get_model(), saved.model);
    assert_eq!(ui.get_prompts().row_count(), 1);
    assert!(ui.get_ready() && crate::ai_features::ready());
    assert!(ui.get_key_unknown() && !ui.get_key_saved());

    // The user closed its prompt.
    ui.set_key_unknown(false);
    drop(asks);
    until(&|| ui.get_key_unknown());
    assert!(!ui.get_key_saved());
    assert_eq!(ui.get_url(), saved.url);

    ui.invoke_add_prompt();
    ui.get_prompts().set_row_data(
        1,
        AiPromptRow {
            name: "Longer".into(),
            instruction: "Make it longer.".into(),
        },
    );
    ui.invoke_save_prompts();
    until(&|| ui.get_prompts_state() == "saved");
    let mut both = saved;
    both.prompts.push(AiPrompt {
        name: "Longer".into(),
        instruction: "Make it longer.".into(),
    });
    assert_eq!(kept(), both);

    // Prompts are saved while Save still waits for the keyring.
    let asks = prompt.lock().unwrap();
    ui.set_url("http://localhost:2/v1".into());
    ui.invoke_save("".into());
    both.url = "http://localhost:2/v1".into();
    until(&|| kept() == both);
    ui.set_prompts_state("".into());
    ui.invoke_save_prompts();
    until(&|| ui.get_prompts_state() == "saved");
    assert_eq!(kept(), both);
    drop(asks);
    until(&|| ui.get_state() == "failed");
    assert_eq!(ui.get_failure(), "saved-keyring");
    // Not when a key was typed, which isn't saved then.
    ui.invoke_save("a new key".into());
    until(&|| ui.get_state() == "failed");
    assert_eq!(ui.get_failure(), "keyring");

    // An older answer comes after the newest one.
    let settle = || {
        while let Ok(event) = waiting.recv_timeout(Duration::from_millis(300)) {
            event();
        }
    };
    settle();
    let asks = prompt.lock().unwrap();
    let asked = {
        let mut answer = answers.lock().unwrap();
        answer.key = Some("removed since".into());
        answer.asked
    };
    ui.invoke_refresh();
    until(&|| answers.lock().unwrap().asked > asked);
    {
        let mut answer = answers.lock().unwrap();
        answer.prompt = Arc::default();
        answer.key = None;
    }
    ui.set_key_unknown(false);
    ui.invoke_refresh();
    until(&|| ui.get_key_unknown());
    drop(asks);
    settle();
    assert!(!ui.get_key_saved(), "an older answer counted");
}
