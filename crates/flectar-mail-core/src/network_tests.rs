use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::net::proxy::{Credentials, ProxyServer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// The proxy in force is the process's: these tests take the turn
// (`proxy::test_turns`), so no other test's core changes it while they check
// it, and their proxies skip every server (`*`), so other tests' connections
// stay direct.

async fn core(directory: &tempfile::TempDir) -> Core {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    core.db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            Ok(())
        })
        .await
        .unwrap();
    core
}

fn manual(kind: ProxyKind, user: &str) -> ManualProxy {
    ManualProxy {
        kind,
        host: " proxy.example ".into(),
        port: 1080,
        user: user.into(),
        bypass: "*".into(),
    }
}

fn reset() {
    proxy::set_app(AppProxy::System);
    proxy::set_account(1, None);
}

#[tokio::test]
async fn manual_proxy_is_saved_with_its_password_and_used() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    core.set_network_settings(
        ProxySettings {
            mode: ProxyMode::Manual,
            manual: manual(ProxyKind::Socks5, "ana"),
        },
        ProxyPassword::Set("s3cret".into()),
    )
    .await
    .unwrap();

    let saved = core.network_settings().await.unwrap();
    assert_eq!(saved.mode, ProxyMode::Manual);
    assert_eq!(saved.manual.host, "proxy.example");
    assert!(core.network_password_saved().await.unwrap());
    let in_force = ProxyServer {
        kind: ProxyKind::Socks5,
        host: "proxy.example".into(),
        port: 1080,
        credentials: Some(Credentials {
            user: "ana".into(),
            password: "s3cret".into(),
        }),
    };
    assert!(
        matches!(&proxy::app_in_force(), AppProxy::Manual(manual) if manual.server == in_force),
        "{:?}",
        proxy::app_in_force()
    );

    // Saving again without a new password keeps it.
    core.set_network_settings(
        ProxySettings {
            mode: ProxyMode::Manual,
            manual: manual(ProxyKind::Socks5, "ana"),
        },
        ProxyPassword::Keep,
    )
    .await
    .unwrap();
    assert!(core.network_password_saved().await.unwrap());

    // A later start loads it before any connection opens.
    reset();
    drop(core);
    let core = Core::start_mail_ui_with_credentials(
        Paths::for_tests(directory.path()),
        Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        )),
    )
    .await
    .unwrap();
    assert!(
        matches!(&proxy::app_in_force(), AppProxy::Manual(manual) if manual.server == in_force),
        "{:?}",
        proxy::app_in_force()
    );

    // Without a user name the password goes.
    core.set_network_settings(
        ProxySettings {
            mode: ProxyMode::Manual,
            manual: manual(ProxyKind::Socks5, ""),
        },
        ProxyPassword::Keep,
    )
    .await
    .unwrap();
    assert!(!core.network_password_saved().await.unwrap());
    reset();
}

#[tokio::test]
async fn a_manual_proxy_needs_a_server_it_can_use() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    for (manual, wrong) in [
        (
            ManualProxy {
                port: 0,
                ..manual(ProxyKind::Http, "")
            },
            "Enter the proxy's server and port.",
        ),
        (
            ManualProxy {
                host: "bad host".into(),
                ..manual(ProxyKind::Http, "")
            },
            "bad host isn't a server name or address.",
        ),
        (
            ManualProxy {
                bypass: "intranet.example, 10.0.0.0/40".into(),
                ..manual(ProxyKind::Http, "")
            },
            "10.0.0.0/40 can't be read as server names or addresses.",
        ),
    ] {
        let error = core
            .set_network_settings(
                ProxySettings {
                    mode: ProxyMode::Manual,
                    manual,
                },
                ProxyPassword::Keep,
            )
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), wrong);
    }
    assert_eq!(
        core.network_settings().await.unwrap(),
        ProxySettings::default()
    );

    // A manual proxy that isn't chosen is kept as it is.
    let unused = ManualProxy {
        port: 0,
        ..manual(ProxyKind::Http, "")
    };
    core.set_network_settings(
        ProxySettings {
            mode: ProxyMode::Direct,
            manual: unused.clone(),
        },
        ProxyPassword::Keep,
    )
    .await
    .unwrap();
    assert_eq!(core.network_settings().await.unwrap().manual, unused);
    assert_eq!(proxy::app_in_force(), AppProxy::Direct);
    reset();
}

/// A keyring that waits for the user, until `prompt` ends, and stays closed.
struct Closed {
    prompt: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl credentials::CredentialStore for Closed {
    fn store(&self, _: i64, _: Slot, _: &str) -> Result<()> {
        Err(CoreError::CredentialStoreUnavailable("closed".into()))
    }
    fn load(&self, _: i64, _: Slot) -> Result<String> {
        let _ = self.prompt.lock().unwrap().recv();
        Err(CoreError::CredentialStoreUnavailable("closed".into()))
    }
    fn delete(&self, _: i64, _: Slot) -> Result<()> {
        Err(CoreError::CredentialStoreUnavailable("closed".into()))
    }
    fn delete_all(&self, _: i64) -> Result<()> {
        Err(CoreError::CredentialStoreUnavailable("closed".into()))
    }
}

#[tokio::test]
async fn a_mode_chosen_while_the_keyring_asks_counts_and_keeps_the_proxy() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let (asks, prompt) = std::sync::mpsc::channel();
    let store = Closed {
        prompt: std::sync::Mutex::new(prompt),
    };
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), Arc::new(store))
            .await
            .unwrap();
    let own = checked_manual(manual(ProxyKind::Socks5, "ana")).unwrap();
    let typed = ProxySettings {
        mode: ProxyMode::Manual,
        manual: own.clone(),
    };
    let (saved, ()) = tokio::join!(
        core.set_network_settings(typed.clone(), ProxyPassword::Keep),
        async {
            while core.network_settings().await.unwrap() != typed {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            core.set_proxy_mode(ProxyMode::Direct).await.unwrap();
            drop(asks);
        }
    );
    saved.unwrap();
    let kept = core.network_settings().await.unwrap();
    assert_eq!((kept.mode, kept.manual), (ProxyMode::Direct, own));
    assert_eq!(proxy::app_in_force(), AppProxy::Direct);
    assert!(core.network_password_saved().await.is_err());
    reset();
}

/// A keyring that waits for the user before it gives, keeps or deletes a
/// proxy's password, until `prompt` ends.
struct AsksUser {
    store: DevelopmentFileCredentialStore,
    prompt: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl AsksUser {
    fn wait(&self, slot: Slot) {
        if slot == Slot::ProxyPassword {
            let _ = self.prompt.lock().unwrap().recv();
        }
    }
}

impl credentials::CredentialStore for AsksUser {
    fn store(&self, account: i64, slot: Slot, secret: &str) -> Result<()> {
        self.wait(slot);
        self.store.store(account, slot, secret)
    }
    fn load(&self, account: i64, slot: Slot) -> Result<String> {
        self.wait(slot);
        self.store.load(account, slot)
    }
    fn delete(&self, account: i64, slot: Slot) -> Result<()> {
        self.store.delete(account, slot)
    }
    fn delete_all(&self, account: i64) -> Result<()> {
        self.store.delete_all(account)
    }
}

/// A core with one account, whose keyring has the passwords of the app's
/// proxy and the account's, and asks the user until the sender is dropped.
async fn asking_core(directory: &tempfile::TempDir) -> (Core, std::sync::mpsc::Sender<()>) {
    let (asks, prompt) = std::sync::mpsc::channel();
    let store = DevelopmentFileCredentialStore::new(directory.path().join("credentials.json"));
    for owner in [APP, 1] {
        credentials::CredentialStore::store(&store, owner, Slot::ProxyPassword, "s3cret").unwrap();
    }
    let store = AsksUser {
        store,
        prompt: std::sync::Mutex::new(prompt),
    };
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), Arc::new(store))
            .await
            .unwrap();
    core.db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            Ok(())
        })
        .await
        .unwrap();
    (core, asks)
}

/// Wait until `done`, for a while.
async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let begun = std::time::Instant::now();
    while !done().await {
        assert!(begun.elapsed() < Duration::from_secs(20), "{what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The password a proxy in force signs in with.
fn password_of(manual: &Manual) -> &str {
    &manual.server.credentials.as_ref().unwrap().password
}

#[tokio::test]
async fn a_stored_proxy_is_in_force_while_the_keyring_asks() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let (core, asks) = asking_core(&directory).await;
    let app_password = || match proxy::app_in_force() {
        AppProxy::Manual(manual) => Some(password_of(&manual).to_owned()),
        _ => None,
    };
    let own_password = || match proxy::account_in_force(1) {
        Some(AccountOverride::Own(manual)) => Some(password_of(&manual).to_owned()),
        _ => None,
    };
    let typed = ProxySettings {
        mode: ProxyMode::Manual,
        manual: manual(ProxyKind::Socks5, "ana"),
    };
    let own = AccountProxy::Own(manual(ProxyKind::Http, "ana"));
    let ((app, account), ()) = tokio::join!(
        async {
            tokio::join!(
                core.set_network_settings(typed, ProxyPassword::Keep),
                core.set_account_network(1, own, ProxyPassword::Keep),
            )
        },
        async {
            until("connections go around the app's proxy", async || {
                app_password().is_some()
            })
            .await;
            until("connections go around the account's proxy", async || {
                own_password().is_some()
            })
            .await;
            assert_eq!(app_password().as_deref(), Some(""));
            assert_eq!(own_password().as_deref(), Some(""));
            // The account had no worker, so only opening its connections
            // again gives it one.
            until("open connections stay around the proxy", async || {
                core.handles.read().await.contains_key(&1)
            })
            .await;
            drop(asks);
        }
    );
    app.unwrap();
    account.unwrap();
    assert_eq!(app_password().as_deref(), Some("s3cret"));
    assert_eq!(own_password().as_deref(), Some("s3cret"));
    reset();
}

#[tokio::test]
async fn connections_open_again_only_once_for_a_keyring_that_stays_closed() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let (asks, prompt) = std::sync::mpsc::channel();
    let store = Closed {
        prompt: std::sync::Mutex::new(prompt),
    };
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), Arc::new(store))
            .await
            .unwrap();
    core.db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            Ok(())
        })
        .await
        .unwrap();
    let own = AccountProxy::Own(manual(ProxyKind::Http, "ana"));
    let (saved, ()) = tokio::join!(
        core.set_account_network(1, own, ProxyPassword::Keep),
        async {
            until("open connections stay around the proxy", async || {
                core.handles.read().await.contains_key(&1)
            })
            .await;
            // Another worker from now on would be of another opening.
            core.handles.write().await.remove(&1).unwrap().abort();
            drop(asks);
        }
    );
    saved.unwrap();
    assert!(!core.handles.read().await.contains_key(&1));
    reset();
}

#[tokio::test]
async fn a_choice_made_while_the_keyring_asks_counts() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let (core, asks) = asking_core(&directory).await;
    let typed = ProxySettings {
        mode: ProxyMode::Manual,
        manual: manual(ProxyKind::Socks5, "ana"),
    };
    let own = AccountProxy::Own(manual(ProxyKind::Http, "ana"));
    let new = |password: &str| ProxyPassword::Set(password.into());
    let ((app, account), ()) = tokio::join!(
        async {
            tokio::join!(
                core.set_network_settings(typed, new("new")),
                core.set_account_network(1, own.clone(), new("new")),
            )
        },
        async {
            // Both saves wait for the keyring, which has nothing yet.
            tokio::time::sleep(Duration::from_millis(100)).await;
            core.set_proxy_mode(ProxyMode::Direct).await.unwrap();
            core.set_account_network(1, AccountProxy::Direct, ProxyPassword::Keep)
                .await
                .unwrap();
            drop(asks);
        }
    );
    app.unwrap();
    account.unwrap();
    let kept = core.network_settings().await.unwrap();
    assert_eq!(
        (kept.mode, kept.manual.host.as_str()),
        (ProxyMode::Direct, "proxy.example")
    );
    assert_eq!(proxy::app_in_force(), AppProxy::Direct);
    let choice = core.account_network(1).await.unwrap().proxy;
    assert_eq!(choice, AccountProxy::Direct);
    assert_eq!(proxy::account_in_force(1), Some(AccountOverride::Direct));
    // The password typed for the older choice of the account has no use.
    until("the older choice's password stays", async || {
        let saved = credentials::load_async(core.credentials.clone(), 1, Slot::ProxyPassword);
        saved.await.is_err()
    })
    .await;
    reset();
}

#[tokio::test]
async fn an_older_choice_of_an_account_is_not_put_in_force_last() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let (core, asks) = asking_core(&directory).await;
    let own = AccountProxy::Own(checked_manual(manual(ProxyKind::Http, "ana")).unwrap());
    let (saved, ()) = tokio::join!(
        core.set_account_network(1, own.clone(), ProxyPassword::Keep),
        async {
            until("the proxy is never stored", async || {
                let config = core.account_config(1).await.unwrap();
                config.settings.connection.proxy == own
            })
            .await;
            core.set_account_network(1, AccountProxy::Direct, ProxyPassword::Keep)
                .await
                .unwrap();
            drop(asks);
        }
    );
    saved.unwrap();
    assert_eq!(proxy::account_in_force(1), Some(AccountOverride::Direct));
    reset();
}

#[tokio::test]
async fn a_password_in_use_stays_while_the_keyring_is_closed() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    let mut typed = ProxySettings {
        mode: ProxyMode::Manual,
        manual: manual(ProxyKind::Socks5, "ana"),
    };
    let with_password = |password: Option<&str>| {
        let manual = checked_manual(manual(ProxyKind::Socks5, "ana")).unwrap();
        Manual::new(&manual, password.map(str::to_owned))
    };
    proxy::set_app(AppProxy::Manual(with_password(Some("s3cret"))));
    proxy::set_app_without_password(AppProxy::Manual(with_password(None)));
    assert_eq!(
        proxy::app_in_force(),
        AppProxy::Manual(with_password(Some("s3cret")))
    );
    // Not for another proxy, nor once it is removed.
    typed.manual.host = "other.example".into();
    proxy::set_app_without_password(AppProxy::Manual(Manual::new(&typed.manual, None)));
    assert!(matches!(proxy::app_in_force(), AppProxy::Manual(m) if password_of(&m).is_empty()));
    core.set_network_settings(typed, ProxyPassword::Set("s3cret".into()))
        .await
        .unwrap();
    assert!(matches!(proxy::app_in_force(), AppProxy::Manual(m) if password_of(&m) == "s3cret"));
    core.remove_proxy_password().await.unwrap();
    assert!(matches!(proxy::app_in_force(), AppProxy::Manual(m) if password_of(&m).is_empty()));
    reset();
}

#[tokio::test]
async fn a_check_names_the_closed_keyring_and_not_the_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let (_, prompt) = std::sync::mpsc::channel();
    let store = Closed {
        prompt: std::sync::Mutex::new(prompt),
    };
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), Arc::new(store))
            .await
            .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).await;
            if request[0] == 5 {
                // A SOCKS5 proxy that breaks off over an empty password.
                let _ = stream.write_all(&[5, 2]).await;
                let _ = stream.read(&mut request).await;
                continue;
            }
            let reply = b"HTTP/1.1 407 Sign in\r\nProxy-Authenticate: Basic\r\n\r\n";
            let _ = stream.write_all(reply).await;
        }
    });
    // No other test has this account, so its proxy is only used here.
    let account = 9_870;
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                     incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
                 VALUES (?1, 'me@test.dev', 'generic', 'password', 'me', 'mail.example', 993,
                         'mail.example', 465, 0, 'imap', '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                [account],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for (kind, user, closed) in [
        (ProxyKind::Http, "ana", true),
        (ProxyKind::Socks5, "ana", true),
        (ProxyKind::Http, "", false),
    ] {
        let own = ManualProxy {
            kind,
            host: "127.0.0.1".into(),
            port,
            user: user.into(),
            bypass: String::new(),
        };
        core.db
            .write(move |conn| {
                let mut config = repo::accounts::get_config(conn, account)?.unwrap();
                config.settings.connection.proxy = AccountProxy::Own(own);
                repo::accounts::set_settings(conn, account, &config.settings)
            })
            .await
            .unwrap();
        core.use_proxy(account, false).await.unwrap();
        let check = core.check_network(Some(account)).await;
        assert_eq!(
            matches!(check, Err(CoreError::CredentialStoreUnavailable(_))),
            closed,
            "{check:?}"
        );
        assert!(
            closed || matches!(check, Ok(NetworkCheck::Proxy(_))),
            "{check:?}"
        );
    }
    server.abort();
    proxy::set_account(account, None);
    reset();
}

#[tokio::test]
async fn an_account_can_have_its_own_proxy_or_none() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    core.set_account_network(
        1,
        AccountProxy::Own(manual(ProxyKind::Http, "ana")),
        ProxyPassword::Set("s3cret".into()),
    )
    .await
    .unwrap();
    let chosen = core.account_network(1).await.unwrap();
    assert!(matches!(&chosen.proxy, AccountProxy::Own(own) if own.host == "proxy.example"));
    assert!(chosen.password_saved);
    assert!(matches!(
        proxy::account_in_force(1),
        Some(AccountOverride::Own(own)) if own.server.credentials.as_ref().is_some_and(|c| c.password == "s3cret")
    ));
    // The app's own password is another.
    assert!(!core.network_password_saved().await.unwrap());

    core.set_account_network(1, AccountProxy::Direct, ProxyPassword::Keep)
        .await
        .unwrap();
    let chosen = core.account_network(1).await.unwrap();
    assert_eq!(chosen.proxy, AccountProxy::Direct);
    assert!(!chosen.password_saved);
    assert_eq!(proxy::account_in_force(1), Some(AccountOverride::Direct));

    core.set_account_network(1, AccountProxy::App, ProxyPassword::Keep)
        .await
        .unwrap();
    assert_eq!(proxy::account_in_force(1), None);
    reset();
}

#[tokio::test]
async fn removing_an_account_forgets_its_proxy() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    core.set_account_network(1, AccountProxy::Direct, ProxyPassword::Keep)
        .await
        .unwrap();
    core.remove_account(1).await.unwrap();
    assert_eq!(proxy::account_in_force(1), None);
    reset();
}

#[tokio::test]
async fn deleting_all_local_data_goes_back_to_the_default_proxy() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    core.set_network_settings(
        ProxySettings {
            mode: ProxyMode::Manual,
            manual: manual(ProxyKind::Socks5, "ana"),
        },
        ProxyPassword::Set("s3cret".into()),
    )
    .await
    .unwrap();
    core.delete_all_local_data().await.unwrap();
    assert_eq!(proxy::app_in_force(), AppProxy::System);
    assert_eq!(
        core.network_settings().await.unwrap(),
        ProxySettings::default()
    );
    assert!(!core.network_password_saved().await.unwrap());
    reset();
}

/// A keyring that can be locked, with the passwords of the app's proxy and of
/// [`BEHIND`]'s, and how often it was asked for one.
struct Keyring {
    store: DevelopmentFileCredentialStore,
    locked: AtomicBool,
    /// Whether it fails to delete, though it is open.
    broken: AtomicBool,
    repeats_prompts: bool,
    loads: AtomicUsize,
    asked_again: AtomicUsize,
    /// What the next deletion waits for once it has begun.
    pause: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

/// An account that no other test has, so its proxy is only used here.
const BEHIND: i64 = 9_871;

impl Keyring {
    fn new(directory: &tempfile::TempDir, repeats_prompts: bool) -> Arc<Self> {
        let store = DevelopmentFileCredentialStore::new(directory.path().join("credentials.json"));
        for owner in [APP, BEHIND] {
            credentials::CredentialStore::store(&store, owner, Slot::ProxyPassword, "s3cret")
                .unwrap();
        }
        Arc::new(Self {
            store,
            locked: AtomicBool::new(true),
            broken: AtomicBool::new(false),
            repeats_prompts,
            loads: AtomicUsize::new(0),
            asked_again: AtomicUsize::new(0),
            pause: std::sync::Mutex::default(),
        })
    }

    fn lock(&self, locked: bool) {
        self.locked.store(locked, Ordering::SeqCst);
    }

    fn loads(&self) -> usize {
        self.loads.load(Ordering::SeqCst)
    }

    /// The password it has, locked or not.
    fn holds(&self, owner: i64) -> Option<String> {
        credentials::CredentialStore::load(&self.store, owner, Slot::ProxyPassword).ok()
    }

    fn open(&self) -> Result<()> {
        match self.locked.load(Ordering::SeqCst) {
            true => Err(CoreError::CredentialStoreUnavailable("locked".into())),
            false => Ok(()),
        }
    }
}

impl credentials::CredentialStore for Keyring {
    fn store(&self, account: i64, slot: Slot, secret: &str) -> Result<()> {
        self.open()?;
        self.store.store(account, slot, secret)
    }
    fn load(&self, account: i64, slot: Slot) -> Result<String> {
        if slot == Slot::ProxyPassword {
            self.loads.fetch_add(1, Ordering::SeqCst);
        }
        self.open()?;
        self.store.load(account, slot)
    }
    fn delete(&self, account: i64, slot: Slot) -> Result<()> {
        self.open()?;
        if self.broken.load(Ordering::SeqCst) {
            return Err(CoreError::Keyring("broken".into()));
        }
        let pause = self.pause.lock().unwrap().take();
        if let Some(pause) = pause {
            let _ = pause.recv();
        }
        self.store.delete(account, slot)
    }
    fn delete_all(&self, account: i64) -> Result<()> {
        self.store.delete_all(account)
    }
    fn ask_again(&self) {
        self.asked_again.fetch_add(1, Ordering::SeqCst);
    }
    fn repeats_prompts(&self) -> bool {
        self.repeats_prompts
    }
}

/// A proxy that isn't there, but that connections take.
fn unreachable(user: &str) -> ManualProxy {
    ManualProxy {
        host: "127.0.0.1".into(),
        port: 9,
        bypass: String::new(),
        ..manual(ProxyKind::Http, user)
    }
}

/// A core with the account [`BEHIND`], whose stored proxy takes a password, as
/// the app's does.
async fn core_behind(directory: &tempfile::TempDir, keyring: &Arc<Keyring>) -> Core {
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), keyring.clone())
            .await
            .unwrap();
    core.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                     incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
                 VALUES (?1, 'me@test.dev', 'generic', 'password', 'me', 'mail.example', 993,
                         'mail.example', 465, 0, 'imap', '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                [BEHIND],
            )?;
            let mut config = repo::accounts::get_config(conn, BEHIND)?.unwrap();
            config.settings.connection.proxy = AccountProxy::Own(unreachable("ana"));
            repo::accounts::set_settings(conn, BEHIND, &config.settings)?;
            let mut settings = repo::settings::get(conn)?;
            settings.proxy = ProxySettings {
                mode: ProxyMode::Manual,
                manual: checked_manual(manual(ProxyKind::Http, "ana"))?,
            };
            repo::settings::set(conn, &settings)
        })
        .await
        .unwrap();
    core
}

/// Connections of [`BEHIND`] for a while, one after the other.
async fn connections() {
    for _ in 0..30 {
        let routes = proxy::mail_routes(Owner::Account(BEHIND), "imaps", "mail.example", 993);
        assert!(matches!(routes[..], [proxy::Route::Proxy(_)]), "{routes:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn password_behind() -> Option<String> {
    match proxy::account_in_force(BEHIND) {
        Some(AccountOverride::Own(manual)) => Some(password_of(&manual).to_owned()),
        _ => None,
    }
}

async fn noted(core: &Core) -> Vec<i64> {
    core.db.read(forgotten_owners).await.unwrap()
}

fn reset_behind() {
    proxy::set_account(BEHIND, None);
    reset();
}

#[tokio::test]
async fn connections_rarely_ask_a_keyring_that_stays_closed() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, false);
    let core = core_behind(&directory, &keyring).await;
    core.use_proxy(BEHIND, false).await.unwrap();
    let before = keyring.loads();
    connections().await;
    connections().await;
    assert_eq!(keyring.loads(), before + 1);
    // A prompt that the user dismissed stays away.
    assert_eq!(keyring.asked_again.load(Ordering::SeqCst), 0);
    // Nothing changed, so no connection opens again.
    assert!(!core.handles.read().await.contains_key(&BEHIND));
    reset_behind();
}

#[tokio::test]
async fn the_password_is_read_again_once_the_keyring_is_open() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, false);
    let core = core_behind(&directory, &keyring).await;
    core.use_proxy(BEHIND, false).await.unwrap();
    assert_eq!(password_behind().as_deref(), Some(""));
    keyring.lock(false);
    connections().await;
    until("the password is never read", async || {
        password_behind().as_deref() == Some("s3cret")
    })
    .await;
    until("the connections don't open again", async || {
        core.handles.read().await.contains_key(&BEHIND)
    })
    .await;
    // That was all: neither the keyring nor the connections hear of it again.
    core.handles.write().await.remove(&BEHIND).unwrap().abort();
    let loads = keyring.loads();
    connections().await;
    assert_eq!(keyring.loads(), loads);
    assert!(!core.handles.read().await.contains_key(&BEHIND));
    reset_behind();
}

#[tokio::test]
async fn the_password_of_the_apps_proxy_is_read_again_too() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, false);
    let core = core_behind(&directory, &keyring).await;
    core.use_proxy(APP, false).await.unwrap();
    assert!(!core.read_proxy_passwords_again().await);
    keyring.lock(false);
    assert!(core.read_proxy_passwords_again().await);
    assert!(matches!(proxy::app_in_force(), AppProxy::Manual(m) if password_of(&m) == "s3cret"));
    reset_behind();
}

#[tokio::test]
async fn a_password_that_nobody_saved_is_not_read_again() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, false);
    keyring.lock(false);
    credentials::CredentialStore::delete_all(&*keyring, BEHIND).unwrap();
    let core = core_behind(&directory, &keyring).await;
    core.use_proxy(BEHIND, false).await.unwrap();
    let loads = keyring.loads();
    connections().await;
    assert_eq!(keyring.loads(), loads);
    reset_behind();
}

#[tokio::test]
async fn a_keyring_that_repeats_its_prompts_is_not_asked_by_connections() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, true);
    let core = core_behind(&directory, &keyring).await;
    core.use_proxy(BEHIND, false).await.unwrap();
    let loads = keyring.loads();
    connections().await;
    assert_eq!(keyring.loads(), loads);
    reset_behind();
}

#[tokio::test]
async fn a_choice_is_saved_while_the_old_password_cannot_be_deleted() {
    let _turn = proxy::test_turns::take();
    for choice in [
        AccountProxy::App,
        AccountProxy::Direct,
        AccountProxy::Own(unreachable("")),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let keyring = Keyring::new(&directory, false);
        let core = core_behind(&directory, &keyring).await;
        core.set_account_network(BEHIND, choice.clone(), ProxyPassword::Keep)
            .await
            .unwrap();
        assert_eq!(core.account_network(BEHIND).await.unwrap().proxy, choice);
        assert_eq!(noted(&core).await, [BEHIND]);
        assert!(keyring.holds(BEHIND).is_some());

        // It doesn't come back with a proxy that takes one.
        keyring.lock(false);
        let own = AccountProxy::Own(unreachable("ben"));
        core.set_account_network(BEHIND, own, ProxyPassword::Keep)
            .await
            .unwrap();
        assert_eq!(password_behind().as_deref(), Some(""));
        assert!(!core.account_network(BEHIND).await.unwrap().password_saved);

        assert!(core.delete_forgotten_proxy_passwords().await);
        assert_eq!(keyring.holds(BEHIND), None);
        assert!(noted(&core).await.is_empty());
        assert!(keyring.holds(APP).is_some());
        reset_behind();
    }
}

#[tokio::test]
async fn the_apps_proxy_is_saved_while_its_old_password_cannot_be_deleted() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, false);
    let core = core_behind(&directory, &keyring).await;
    // Only what the user asks to remove has to go at once.
    let removed = core.remove_proxy_password().await;
    assert!(matches!(
        removed,
        Err(CoreError::CredentialStoreUnavailable(_))
    ));
    let open = ProxySettings {
        mode: ProxyMode::Manual,
        manual: checked_manual(manual(ProxyKind::Http, "")).unwrap(),
    };
    core.set_network_settings(open.clone(), ProxyPassword::Keep)
        .await
        .unwrap();
    assert_eq!(core.network_settings().await.unwrap(), open);
    assert!(matches!(proxy::app_in_force(), AppProxy::Manual(m) if m.server.credentials.is_none()));
    assert_eq!(noted(&core).await, [APP]);
    drop(core);

    // The next launch deletes it once the window is up.
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), keyring.clone())
            .await
            .unwrap();
    keyring.lock(false);
    core.proxy_passwords_may_go();
    until("the password stays in the keyring", async || {
        keyring.holds(APP).is_none() && noted(&core).await.is_empty()
    })
    .await;
    assert!(keyring.holds(BEHIND).is_some());
    reset_behind();
}

#[tokio::test]
async fn a_new_password_is_not_deleted_for_the_old_one() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, false);
    let core = core_behind(&directory, &keyring).await;
    core.db
        .write(|conn| set_forgotten(conn, BEHIND, true))
        .await
        .unwrap();
    keyring.lock(false);
    let (go_on, pause) = std::sync::mpsc::channel();
    *keyring.pause.lock().unwrap() = Some(pause);
    let own = AccountProxy::Own(unreachable("ana"));
    let (_, saved, ()) = tokio::join!(
        core.delete_forgotten_proxy_passwords(),
        async {
            until("nothing is deleted", async || {
                keyring.pause.lock().unwrap().is_none()
            })
            .await;
            let new = ProxyPassword::Set("new".into());
            core.set_account_network(BEHIND, own, new).await
        },
        async {
            until("nothing is deleted", async || {
                keyring.pause.lock().unwrap().is_none()
            })
            .await;
            // Time to save the new one, if nothing holds that back.
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(go_on);
        }
    );
    saved.unwrap();
    assert_eq!(keyring.holds(BEHIND).as_deref(), Some("new"));
    assert_eq!(password_behind().as_deref(), Some("new"));
    assert!(noted(&core).await.is_empty());
    assert!(core.delete_forgotten_proxy_passwords().await);
    assert_eq!(keyring.holds(BEHIND).as_deref(), Some("new"));
    reset_behind();
}

#[tokio::test]
async fn a_removed_password_that_stays_in_the_keyring_does_not_count() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, false);
    let core = core_behind(&directory, &keyring).await;
    keyring.lock(false);
    keyring.broken.store(true, Ordering::SeqCst);
    core.remove_proxy_password().await.unwrap();
    assert!(!core.network_password_saved().await.unwrap());
    assert!(matches!(proxy::app_in_force(), AppProxy::Manual(m) if password_of(&m).is_empty()));
    assert_eq!(noted(&core).await, [APP]);
    reset_behind();
}

#[tokio::test]
async fn a_new_mailbox_keeps_its_password_under_a_removed_accounts_number() {
    let _turn = proxy::test_turns::take();
    let directory = tempfile::tempdir().unwrap();
    let keyring = Keyring::new(&directory, false);
    let core = core_behind(&directory, &keyring).await;
    keyring.lock(false);
    let mailbox = BEHIND + 1;
    // Left by the account that had the number.
    core.db
        .write(move |conn| set_forgotten(conn, mailbox, true))
        .await
        .unwrap();
    let own = AccountProxy::Own(unreachable("ana"));
    core.copy_account_proxy(BEHIND, mailbox, &own)
        .await
        .unwrap();
    let saved = core.saved_proxy_password(mailbox).await.unwrap();
    assert_eq!(saved.as_deref(), Some("s3cret"));
    assert!(core.delete_forgotten_proxy_passwords().await);
    assert_eq!(keyring.holds(mailbox).as_deref(), Some("s3cret"));
    reset_behind();
}
