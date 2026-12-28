//! Flectar Mail Sync between two app cores through a real sync server, started
//! from the binary that `FLECTAR_MAIL_SYNC_SERVER` names (build it in
//! flectar/mail-sync with `cargo build -p flectar-mail-sync-server`). The
//! test is skipped without it: the server is not part of the app's build.

use flectar_mail_core::{
    Core,
    accounts::credentials::{CredentialStore, Slot},
    archive_by_date::ArchiveBy,
    config::Paths,
    device_sync::{DeviceSyncState, PairingEvent, SyncBillingStatus, SyncCodeOutcome},
    error::{CoreError, Result},
    events::CoreEvent,
    models::{
        AccountSettings, Address, AuthKind, ConnectionSecurity, DraftAttachmentIn, Favorite,
        MailConnectionSettings, MailProfile, MailProtocol, PortableAccountConfig, Provider,
        QueueSendArgs, SaveDraftArgs, Signature, SignatureDefaults, now_ms, roles,
    },
};
use std::collections::HashMap;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct MemoryCredentials {
    secrets: Mutex<HashMap<(i64, Slot), String>>,
    /// Like a keyring not unlocked yet: nothing can be read or changed.
    locked: AtomicBool,
}

impl MemoryCredentials {
    fn check(&self) -> Result<()> {
        if self.locked.load(Ordering::SeqCst) {
            return Err(CoreError::CredentialStoreUnavailable("locked".into()));
        }
        Ok(())
    }
}

impl CredentialStore for MemoryCredentials {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
        self.check()?;
        self.secrets
            .lock()
            .unwrap()
            .insert((account_id, slot), secret.into());
        Ok(())
    }

    fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
        self.check()?;
        self.secrets
            .lock()
            .unwrap()
            .get(&(account_id, slot))
            .cloned()
            .ok_or_else(|| CoreError::Auth("no stored credential".into()))
    }

    fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
        self.check()?;
        self.secrets.lock().unwrap().remove(&(account_id, slot));
        Ok(())
    }

    fn delete_all(&self, account_id: i64) -> Result<()> {
        self.check()?;
        self.secrets
            .lock()
            .unwrap()
            .retain(|(owner, _), _| *owner != account_id);
        Ok(())
    }
}

struct Server {
    child: Child,
    url: String,
    binary: String,
    dir: tempfile::TempDir,
}

impl Server {
    /// A code from the server's own command, as whoever runs it makes one.
    fn create_code(&self) -> String {
        let output = Command::new(&self.binary)
            .args(["codes", "create", "--database"])
            .arg(self.dir.path().join("sync.db"))
            .env("RUST_LOG", "warn")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start_server() -> Option<Server> {
    start_server_with(&[]).await
}

/// A server with more settings, such as billing.
async fn start_server_with(env: &[(&str, &str)]) -> Option<Server> {
    let Ok(binary) = std::env::var("FLECTAR_MAIL_SYNC_SERVER") else {
        eprintln!("skipped: set FLECTAR_MAIL_SYNC_SERVER to a flectar-mail-sync-server binary");
        return None;
    };
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let dir = tempfile::tempdir().unwrap();
    let url = format!("http://127.0.0.1:{port}");
    let child = Command::new(&binary)
        .env("FLECTAR_MAIL_SYNC_PUBLIC_URL", &url)
        .env("FLECTAR_MAIL_SYNC_LISTEN", format!("127.0.0.1:{port}"))
        .env("FLECTAR_MAIL_SYNC_DATABASE", dir.path().join("sync.db"))
        .env("RUST_LOG", "warn")
        .envs(env.iter().copied())
        .spawn()
        .unwrap();
    let server = Server {
        child,
        url,
        binary,
        dir,
    };
    let http = flectar_mail_core::net::tls::client_builder()
        .build()
        .unwrap();
    for _ in 0..100 {
        if http
            .get(format!("{}/healthz", server.url))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            return Some(server);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the sync server did not start");
}

async fn start_core(dir: &std::path::Path) -> Core {
    start_core_with(dir, Arc::new(MemoryCredentials::default())).await
}

async fn start_core_with(dir: &std::path::Path, credentials: Arc<MemoryCredentials>) -> Core {
    Core::start_mail_ui_with_credentials(Paths::for_tests(dir), credentials)
        .await
        .unwrap()
}

fn imap_account(email: &str) -> PortableAccountConfig {
    PortableAccountConfig {
        email: email.into(),
        display_name: Some("Work".into()),
        name: None,
        provider: Provider::Generic,
        auth_kind: AuthKind::Password,
        mail_protocol: MailProtocol::Imap,
        username: email.into(),
        jmap_url: String::new(),
        jmap_account_id: None,
        ews_url: String::new(),
        incoming_host: "imap.example.com".into(),
        incoming_port: 993,
        smtp_host: "smtp.example.com".into(),
        smtp_port: 465,
        settings: AccountSettings::new(MailConnectionSettings::new(
            ConnectionSecurity::Tls,
            ConnectionSecurity::Tls,
        )),
    }
}

/// A JMAP account whose server is never reached.
fn jmap_account(email: &str) -> PortableAccountConfig {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    PortableAccountConfig {
        mail_protocol: MailProtocol::Jmap,
        jmap_url: format!("http://127.0.0.1:{port}/.well-known/jmap"),
        jmap_account_id: None,
        ..imap_account(email)
    }
}

/// The next event of `pairing` that `matches`.
async fn pairing_event(
    events: &mut tokio::sync::broadcast::Receiver<CoreEvent>,
    pairing: u64,
    matches: impl Fn(&PairingEvent) -> bool,
) -> PairingEvent {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(CoreEvent::DeviceSyncPairing {
                pairing: from,
                event,
            }) = events.recv().await
                && from == pairing
                && matches(&event)
            {
                return event;
            }
        }
    })
    .await
    .expect("the pairing event arrives")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_devices_share_accounts_and_preferences() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let phone = start_core(phone_dir.path()).await;

    // The laptop has an account and its preferences, and turns sync on.
    laptop
        .import_account_configs(vec![imap_account("me@example.com")])
        .await
        .unwrap();
    let mut settings = laptop.get_settings().await.unwrap();
    settings.theme = "carbon".into();
    settings.show_avatars = false;
    // A per-device preference, which must not travel.
    settings.background.keep_running_on_close = true;
    settings.background.show_tray_icon = true;
    settings.background.start_in_background = true;
    settings.background.hide_dock_icon = true;
    laptop.set_settings(settings).await.unwrap();
    laptop
        .save_snippet(
            None,
            "Thanks".into(),
            Some("ty".into()),
            None,
            "Thanks for your message!".into(),
        )
        .await
        .unwrap();
    let words = laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert_eq!(words.split(' ').count(), 24);
    assert!(laptop.device_sync_run().await.unwrap());

    // The phone has its own preferences, and joins with a short code.
    let mut phone_settings = phone.get_settings().await.unwrap();
    phone_settings.theme = "snow".into();
    phone.set_settings(phone_settings).await.unwrap();
    let mut laptop_events = laptop.bus.subscribe();
    let mut phone_events = phone.bus.subscribe();
    let invitation = laptop.device_sync_invite(true).await.unwrap();
    let code = invitation.code.clone().expect("a short code to show");
    // Accepting before any device asks must not let the next one in unseen.
    laptop.device_sync_accept(invitation.pairing);
    let joining = phone
        .device_sync_join_with_code(Some(server.url.clone()), code)
        .await
        .unwrap();
    let PairingEvent::Request {
        words: laptop_words,
    } = pairing_event(&mut laptop_events, invitation.pairing, |event| {
        matches!(event, PairingEvent::Request { .. })
    })
    .await
    else {
        unreachable!()
    };
    let PairingEvent::Waiting { words: phone_words } =
        pairing_event(&mut phone_events, joining, |event| {
            matches!(event, PairingEvent::Waiting { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(
        laptop_words, phone_words,
        "both screens show the same words"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        phone.device_sync_status().state,
        DeviceSyncState::Off,
        "the phone waits for a decision made after its request"
    );
    // A decision for another pairing is ignored too.
    laptop.device_sync_accept(invitation.pairing + 1);
    laptop.device_sync_accept(invitation.pairing);
    pairing_event(&mut phone_events, joining, |event| {
        *event == PairingEvent::Joined
    })
    .await;

    // The phone takes the group's account and preferences, not its own.
    assert!(phone.device_sync_run().await.unwrap());
    let accounts = phone.list_accounts().await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].email, "me@example.com");
    assert_eq!(accounts[0].sync_state, "needs_reauth", "it asks to sign in");
    let synced = phone.get_settings().await.unwrap();
    assert_eq!(synced.theme, "carbon");
    assert!(!synced.show_avatars);
    assert_eq!(
        synced.background,
        Default::default(),
        "per-device preferences stay"
    );
    assert_eq!(phone.device_sync_status().devices.len(), 2);
    let templates = phone.list_snippets().await.unwrap();
    assert_eq!(templates.len(), 1, "templates follow the user");
    assert_eq!(templates[0].shortcut.as_deref(), Some("ty"));

    // A change on the phone reaches the laptop.
    let mut synced = phone.get_settings().await.unwrap();
    synced.conversation_view = false;
    phone.set_settings(synced).await.unwrap();
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert!(!laptop.get_settings().await.unwrap().conversation_view);

    // An account removed on the laptop stays on the phone, synced no more:
    // sync alone never removes an account, its sign-in or its mail.
    let laptop_account = laptop.list_accounts().await.unwrap()[0].id;
    laptop.remove_account(laptop_account).await.unwrap();
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    assert_eq!(phone.list_accounts().await.unwrap().len(), 1);
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert!(
        laptop.list_accounts().await.unwrap().is_empty(),
        "nor does it come back"
    );

    // The laptop removes the phone. Only the server tells the phone, which
    // can't check it: the phone stops syncing and keeps everything, its
    // sync keys and state too.
    let phone_id = phone
        .device_sync_status()
        .devices
        .iter()
        .find(|device| device.this_device)
        .unwrap()
        .id
        .clone();
    laptop.device_sync_remove_device(phone_id).await.unwrap();
    phone.device_sync_run().await.unwrap();
    let status = phone.device_sync_status();
    assert_eq!(status.state, DeviceSyncState::Removed);
    assert!(status.server_url.is_some(), "still set up");
    assert_eq!(phone.get_settings().await.unwrap().theme, "carbon");
    assert_eq!(phone.list_accounts().await.unwrap().len(), 1);
}

/// Pair `joining` into `existing`'s group with a short code.
async fn join_with_code(existing: &Core, joining: &Core, url: &str) {
    let mut existing_events = existing.bus.subscribe();
    let mut joining_events = joining.bus.subscribe();
    let invitation = existing.device_sync_invite(true).await.unwrap();
    let code = invitation.code.clone().expect("a short code to show");
    let pairing = joining
        .device_sync_join_with_code(Some(url.to_owned()), code)
        .await
        .unwrap();
    pairing_event(&mut existing_events, invitation.pairing, |event| {
        matches!(event, PairingEvent::Request { .. })
    })
    .await;
    existing.device_sync_accept(invitation.pairing);
    pairing_event(&mut joining_events, pairing, |event| {
        *event == PairingEvent::Joined
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resetting_a_device_leaves_the_others_their_data() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = Arc::new(start_core(laptop_dir.path()).await);
    let phone = start_core(phone_dir.path()).await;
    laptop
        .import_account_configs(vec![
            imap_account("one@example.com"),
            imap_account("two@example.com"),
            imap_account("three@example.com"),
        ])
        .await
        .unwrap();
    laptop
        .save_snippet(
            None,
            "Thanks".into(),
            Some("ty".into()),
            None,
            "Thanks!".into(),
        )
        .await
        .unwrap();
    let mut settings = laptop.get_settings().await.unwrap();
    settings.theme = "carbon".into();
    laptop.set_settings(settings).await.unwrap();
    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    join_with_code(&laptop, &phone, &server.url).await;
    assert!(phone.device_sync_run().await.unwrap());
    assert_eq!(phone.list_accounts().await.unwrap().len(), 3);

    // Sync keeps running on the laptop while it deletes everything.
    let syncing = {
        let laptop = laptop.clone();
        tokio::spawn(async move {
            for _ in 0..50 {
                let _ = laptop.device_sync_run().await;
            }
        })
    };
    laptop.delete_all_local_data().await.unwrap();
    syncing.await.unwrap();
    assert!(laptop.list_accounts().await.unwrap().is_empty());
    assert_eq!(laptop.device_sync_status().state, DeviceSyncState::Off);

    // The phone keeps the group's accounts, templates and preferences.
    phone.device_sync_run().await.unwrap();
    assert_eq!(phone.list_accounts().await.unwrap().len(), 3);
    assert_eq!(phone.list_snippets().await.unwrap().len(), 1);
    assert_eq!(phone.get_settings().await.unwrap().theme, "carbon");
    assert_eq!(
        phone.device_sync_status().devices.len(),
        1,
        "the laptop left the group"
    );
}

/// Wait until `done`, for up to ten seconds.
async fn eventually(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out");
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_profile_takes_an_account_that_arrives_with_it() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let phone = start_core(phone_dir.path()).await;
    laptop
        .import_account_configs(vec![imap_account("work@example.com")])
        .await
        .unwrap();
    let work = laptop.list_accounts().await.unwrap()[0].id;
    let mut settings = laptop.get_settings().await.unwrap();
    settings.mail_profiles = vec![MailProfile {
        id: "work".into(),
        name: "Work".into(),
        color: "#3366ff".into(),
        account_ids: vec![work],
    }];
    laptop.set_settings(settings).await.unwrap();
    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    join_with_code(&laptop, &phone, &server.url).await;
    assert!(phone.device_sync_run().await.unwrap());
    let profile = |core: &Core| {
        let core = core.clone();
        async move {
            core.get_settings().await.unwrap().mail_profiles[0]
                .account_ids
                .len()
        }
    };
    assert_eq!(profile(&phone).await, 1);

    // A new account goes into the profile on the laptop: the phone takes
    // both in one run.
    laptop
        .import_account_configs(vec![imap_account("team@example.com")])
        .await
        .unwrap();
    let team = laptop
        .list_accounts()
        .await
        .unwrap()
        .into_iter()
        .find(|account| account.email == "team@example.com")
        .unwrap()
        .id;
    let mut settings = laptop.get_settings().await.unwrap();
    settings.mail_profiles[0].account_ids.push(team);
    laptop.set_settings(settings).await.unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    phone.device_sync_run().await.unwrap();
    assert_eq!(profile(&phone).await, 2);
    // And never sends its older profile back.
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert_eq!(profile(&laptop).await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_senders_follow_the_user_to_every_device() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let phone = start_core(phone_dir.path()).await;
    let blocked = |core: &Core| {
        let core = core.clone();
        async move {
            core.blocked_senders()
                .await
                .unwrap()
                .into_iter()
                .map(|sender| sender.address)
                .collect::<Vec<_>>()
        }
    };

    // Each device blocked someone before it had sync.
    laptop.block_sender("News@Example.com").await.unwrap();
    phone.block_sender("ads@example.com").await.unwrap();
    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    let mut laptop_events = laptop.bus.subscribe();
    join_with_code(&laptop, &phone, &server.url).await;

    // The phone takes the laptop's list and keeps its own, which goes to the
    // laptop.
    assert!(phone.device_sync_run().await.unwrap());
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    let both = ["ads@example.com", "news@example.com"];
    assert_eq!(blocked(&phone).await, both);
    assert_eq!(blocked(&laptop).await, both);
    let mut told = false;
    loop {
        match laptop_events.try_recv() {
            Ok(event) => told |= matches!(event, CoreEvent::BlockedSendersChanged),
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    assert!(told, "the app hears of the change");

    // Unblocked on the phone, the sender is unblocked on the laptop too.
    phone.unblock_sender("news@example.com").await.unwrap();
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert_eq!(blocked(&laptop).await, ["ads@example.com"]);

    // Blocked again on the laptop, it is blocked on the phone again.
    laptop.block_sender("news@example.com").await.unwrap();
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    assert_eq!(blocked(&phone).await, both);
}

async fn high_seq(core: &Core) -> i64 {
    core.db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM device_sync_mirror",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_mailbox_over_two_protocols_settles() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let phone = start_core(phone_dir.path()).await;
    laptop
        .import_account_configs(vec![imap_account("me@example.com")])
        .await
        .unwrap();
    phone
        .import_account_configs(vec![jmap_account("me@example.com")])
        .await
        .unwrap();
    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    join_with_code(&laptop, &phone, &server.url).await;
    for _ in 0..3 {
        phone.device_sync_run().await.unwrap();
        laptop.device_sync_run().await.unwrap();
    }
    let settled = high_seq(&laptop).await;
    for _ in 0..3 {
        phone.device_sync_run().await.unwrap();
        laptop.device_sync_run().await.unwrap();
    }
    assert_eq!(
        high_seq(&laptop).await,
        settled,
        "nothing goes back and forth"
    );
    // Each device keeps its own.
    let protocols = |accounts: Vec<flectar_mail_core::models::Account>| {
        accounts
            .into_iter()
            .map(|account| account.mail_protocol)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        protocols(laptop.list_accounts().await.unwrap()),
        vec![MailProtocol::Imap]
    );
    assert_eq!(
        protocols(phone.list_accounts().await.unwrap()),
        vec![MailProtocol::Jmap]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_rejoins_drops_what_was_deleted_meanwhile() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let phone = start_core(phone_dir.path()).await;
    laptop
        .save_snippet(
            None,
            "Thanks".into(),
            Some("ty".into()),
            None,
            "Thanks!".into(),
        )
        .await
        .unwrap();
    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    join_with_code(&laptop, &phone, &server.url).await;
    assert!(phone.device_sync_run().await.unwrap());
    assert_eq!(phone.list_snippets().await.unwrap().len(), 1);

    // The phone leaves, and the template goes while it is away.
    phone.device_sync_turn_off().await.unwrap();
    let template = laptop.list_snippets().await.unwrap()[0].id;
    laptop.delete_snippet(template).await.unwrap();
    assert!(laptop.device_sync_run().await.unwrap());

    // Back in the group, the phone drops it too, and it never comes back.
    join_with_code(&laptop, &phone, &server.url).await;
    for _ in 0..2 {
        phone.device_sync_run().await.unwrap();
        laptop.device_sync_run().await.unwrap();
    }
    assert!(phone.list_snippets().await.unwrap().is_empty());
    assert!(laptop.list_snippets().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turning_off_with_a_locked_keyring_changes_nothing() {
    let Some(server) = start_server().await else {
        return;
    };
    let credentials = Arc::new(MemoryCredentials::default());
    let dir = tempfile::tempdir().unwrap();
    let laptop = start_core_with(dir.path(), credentials.clone()).await;
    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert!(laptop.device_sync_run().await.unwrap());

    // The keys couldn't go, so the device stays in its group, as it was.
    credentials.locked.store(true, Ordering::SeqCst);
    assert!(laptop.device_sync_turn_off().await.is_err());
    assert_eq!(laptop.device_sync_status().state, DeviceSyncState::Idle);
    credentials.locked.store(false, Ordering::SeqCst);
    assert!(
        laptop.device_sync_run().await.unwrap(),
        "still in its group"
    );

    laptop.device_sync_turn_off().await.unwrap();
    assert_eq!(laptop.device_sync_status().state, DeviceSyncState::Off);
    assert!(credentials.load(0, Slot::DeviceSync).is_err());
}

#[test]
fn a_locked_keyring_at_startup_keeps_sync_on() {
    let credentials = Arc::new(MemoryCredentials::default());
    let dir = tempfile::tempdir().unwrap();
    // Each runtime is one run of the app: dropping it stops every task.
    let first = runtime();
    let Some(server) = first.block_on(start_server()) else {
        return;
    };
    first.block_on(async {
        let laptop = start_core_with(dir.path(), credentials.clone()).await;
        laptop
            .device_sync_turn_on(Some(server.url.clone()))
            .await
            .unwrap();
        assert!(laptop.device_sync_run().await.unwrap());
    });
    drop(first);

    // The app starts before the keyring is unlocked.
    credentials.locked.store(true, Ordering::SeqCst);
    runtime().block_on(async {
        let laptop = start_core_with(dir.path(), credentials.clone()).await;
        laptop.notify_ui_ready();
        eventually(|| matches!(laptop.device_sync_status().state, DeviceSyncState::Error(_))).await;

        // Once it is unlocked, sync carries on where it was.
        credentials.locked.store(false, Ordering::SeqCst);
        laptop.device_sync_now();
        eventually(|| laptop.device_sync_status().state == DeviceSyncState::Idle).await;
        assert!(laptop.device_sync_run().await.unwrap());
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clearing_the_ai_key_keeps_the_sync_keys() {
    let credentials = Arc::new(MemoryCredentials::default());
    credentials.store(0, Slot::DeviceSync, "sync keys").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let core = start_core_with(dir.path(), credentials.clone()).await;
    core.set_ai_key("sk-test".into()).await.unwrap();
    core.set_ai_key(String::new()).await.unwrap();
    assert!(credentials.load(0, Slot::AiApiKey).is_err());
    assert_eq!(credentials.load(0, Slot::DeviceSync).unwrap(), "sync keys");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starting_over_brings_no_new_trial() {
    let Some(server) = start_server_with(&[
        ("FLECTAR_MAIL_SYNC_STRIPE_SECRET_KEY", "sk_test_x"),
        ("FLECTAR_MAIL_SYNC_STRIPE_WEBHOOK_SECRET", "whsec_x"),
        ("FLECTAR_MAIL_SYNC_STRIPE_PRICE_MONTHLY", "price_monthly"),
        (
            "FLECTAR_MAIL_SYNC_BILLING_RETURN_URL",
            "https://flectar.test/sync",
        ),
        ("FLECTAR_MAIL_SYNC_TRIAL_DAYS", "14"),
        ("FLECTAR_MAIL_SYNC_STRIPE_API", "http://127.0.0.1:9"),
    ])
    .await
    else {
        return;
    };
    let credentials = Arc::new(MemoryCredentials::default());
    let dir = tempfile::tempdir().unwrap();
    let laptop = start_core_with(dir.path(), credentials.clone()).await;
    let url = Some(server.url.clone());
    let offer = laptop
        .device_sync_offer(url.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(offer.trial_days, 14);
    laptop.device_sync_turn_on(url.clone()).await.unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    let billing = laptop.device_sync_status().billing.unwrap();
    assert_eq!(billing.status, SyncBillingStatus::Trial);

    // Deleting sync and turning it on again starts a group without one.
    laptop.device_sync_delete_everywhere().await.unwrap();
    let offer = laptop
        .device_sync_offer(url.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(offer.trial_days, 0);
    laptop.device_sync_turn_on(url.clone()).await.unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    let status = laptop.device_sync_status();
    assert_eq!(status.state, DeviceSyncState::PaymentRequired);
    assert_eq!(status.billing.unwrap().status, SyncBillingStatus::Expired);

    // The app's own data can go: the credential store remembers.
    drop(laptop);
    credentials.delete(0, Slot::DeviceSync).unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let reinstalled = start_core_with(fresh.path(), credentials).await;
    let offer = reinstalled.device_sync_offer(url).await.unwrap().unwrap();
    assert_eq!(offer.trial_days, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploads_wait_for_payment_on_a_server_that_charges() {
    // No trial, and no Stripe to reach: refusing uploads never needs it.
    let Some(server) = start_server_with(&[
        ("FLECTAR_MAIL_SYNC_STRIPE_SECRET_KEY", "sk_test_x"),
        ("FLECTAR_MAIL_SYNC_STRIPE_WEBHOOK_SECRET", "whsec_x"),
        ("FLECTAR_MAIL_SYNC_STRIPE_PRICE_MONTHLY", "price_monthly"),
        (
            "FLECTAR_MAIL_SYNC_BILLING_RETURN_URL",
            "https://flectar.test/sync",
        ),
        ("FLECTAR_MAIL_SYNC_TRIAL_DAYS", "0"),
        ("FLECTAR_MAIL_SYNC_STRIPE_API", "http://127.0.0.1:9"),
    ])
    .await
    else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let laptop = start_core(dir.path()).await;

    // The offer shows before sync is on.
    let offer = laptop
        .device_sync_offer(Some(server.url.clone()))
        .await
        .unwrap()
        .expect("the server charges");
    assert_eq!(offer.trial_days, 0);

    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    // This device's records can't upload, but the run itself succeeds.
    assert!(laptop.device_sync_run().await.unwrap());
    let status = laptop.device_sync_status();
    assert_eq!(status.state, DeviceSyncState::PaymentRequired);
    let billing = status.billing.expect("the status says what the group pays");
    assert_eq!(billing.status, SyncBillingStatus::Expired);
    assert!(billing.trial_ends_at.is_some());
}

#[tokio::test]
async fn a_code_makes_syncing_free_for_a_year() {
    let Some(server) = start_server_with(&[
        ("FLECTAR_MAIL_SYNC_STRIPE_SECRET_KEY", "sk_test_x"),
        ("FLECTAR_MAIL_SYNC_STRIPE_WEBHOOK_SECRET", "whsec_x"),
        ("FLECTAR_MAIL_SYNC_STRIPE_PRICE_MONTHLY", "price_monthly"),
        (
            "FLECTAR_MAIL_SYNC_BILLING_RETURN_URL",
            "https://flectar.test/sync",
        ),
        ("FLECTAR_MAIL_SYNC_TRIAL_DAYS", "0"),
        ("FLECTAR_MAIL_SYNC_STRIPE_API", "http://127.0.0.1:9"),
    ])
    .await
    else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let laptop = start_core(dir.path()).await;
    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert!(laptop.device_sync_run().await.unwrap());
    assert_eq!(
        laptop.device_sync_status().state,
        DeviceSyncState::PaymentRequired
    );

    // Codes made while the server runs work at once, however they're typed.
    let code = server.create_code();
    let typed = code.to_lowercase().replace('-', " ");
    assert_eq!(
        laptop.device_sync_redeem_code(typed).await.unwrap(),
        SyncCodeOutcome::Redeemed
    );
    let billing = laptop.device_sync_status().billing.unwrap();
    assert_eq!(billing.status, SyncBillingStatus::Granted);
    let year_from_now = now_ms() + 365 * 24 * 60 * 60 * 1000;
    let free_until = billing.free_until.unwrap();
    assert!((year_from_now - 60_000..=year_from_now).contains(&free_until));

    // The changes that waited upload now.
    assert!(laptop.device_sync_run().await.unwrap());
    assert_eq!(laptop.device_sync_status().state, DeviceSyncState::Idle);

    assert_eq!(
        laptop.device_sync_redeem_code(code).await.unwrap(),
        SyncCodeOutcome::Used
    );
    assert_eq!(
        laptop
            .device_sync_redeem_code("0000-0000-0000-0000".into())
            .await
            .unwrap(),
        SyncCodeOutcome::Unknown
    );
}

/// The state and due time of a device's send of its scheduled draft.
async fn send_of(core: &Core) -> Option<(String, i64)> {
    core.db
        .read(|conn| {
            use rusqlite::OptionalExtension;
            Ok(conn
                .query_row(
                    "SELECT state, not_before FROM pending_actions
                     WHERE kind = 'send' ORDER BY id DESC LIMIT 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?)
        })
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduled_send_goes_out_from_one_device() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let phone = start_core(phone_dir.path()).await;
    laptop
        .import_account_configs(vec![jmap_account("me@example.com")])
        .await
        .unwrap();
    let words = laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    phone
        .device_sync_recover(Some(server.url.clone()), words)
        .await
        .unwrap();
    phone.device_sync_run().await.unwrap();
    let laptop_account = laptop.list_accounts().await.unwrap()[0].id;
    let phone_account = phone.list_accounts().await.unwrap()[0].id;
    // Both are signed in: a device waiting for a sign-in leaves its sends to
    // the others.
    for (core, account) in [(&laptop, laptop_account), (&phone, phone_account)] {
        core.db
            .write(move |conn| {
                flectar_mail_core::db::repo::accounts::set_sync_state(conn, account, "idle")
            })
            .await
            .unwrap();
    }

    // The laptop schedules a draft, which reaches the mail server as Email
    // "E1" (the JMAP server here is a stand-in: nothing is ever sent).
    let draft = laptop
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: laptop_account,
            from: None,
            to: vec![Address {
                name: None,
                email: "alice@example.com".into(),
            }],
            cc: vec![],
            bcc: vec![],
            subject: "Monday plans".into(),
            body_text: "See you on Monday.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![],
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
    // Within a minute: the device that claims it then also says it is
    // sending it, which a send waits for.
    let send_at = now_ms() + 50_000;
    laptop
        .queue_send(QueueSendArgs {
            draft_id: draft,
            send_at: Some(send_at),
            remind_at: None,
        })
        .await
        .unwrap();
    let message_id = laptop
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET jmap_id = 'E1' WHERE id = ?1",
                rusqlite::params![draft],
            )?;
            conn.execute(
                "UPDATE pending_actions SET state = 'done' WHERE kind = 'save_draft'",
                [],
            )?;
            Ok(conn.query_row(
                "SELECT message_id FROM messages WHERE id = ?1",
                rusqlite::params![draft],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    // It claims the send and says it is sending it, the server takes both,
    // and it lets the send go out at its time.
    laptop.device_sync_run().await.unwrap();
    assert_eq!(
        send_of(&laptop).await,
        Some(("pending".into(), send_at)),
        "the laptop sends it"
    );

    // The phone has the draft from the mail server, and holds a send of it.
    phone
        .db
        .write(move |conn| {
            let drafts = flectar_mail_core::db::repo::folders::upsert(
                conn,
                phone_account,
                "Drafts",
                None,
                Some(roles::DRAFTS),
            )?;
            conn.execute(
                "INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                 VALUES (77, ?1, 'monday plans', 1)",
                rusqlite::params![phone_account],
            )?;
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                       from_addr, date, is_read, is_draft, jmap_id)
                 VALUES (77, ?1, ?2, ?3, 'Monday plans', 'me@example.com', 1, 1, 1, 'E1')",
                rusqlite::params![phone_account, drafts, message_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    phone.device_sync_run().await.unwrap();
    let scheduled = phone.scheduled_sends().await.unwrap();
    assert_eq!(scheduled.len(), 1, "it shows in the phone's Scheduled view");
    assert_eq!(scheduled[0].send_at, send_at);
    let (state, due) = send_of(&phone).await.unwrap();
    assert_eq!(state, "pending");
    assert_eq!(due, i64::MAX, "the laptop's claim holds the phone's send");

    // "Send now" on the phone: the laptop, which holds the claim, sends it
    // now. Only the device holding a claim gives it up.
    assert!(phone.send_now(scheduled[0].action_id).await.unwrap());
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    let (_, due) = send_of(&laptop).await.unwrap();
    assert!(due <= now_ms(), "the laptop sends it now");
    phone.device_sync_run().await.unwrap();
    assert_eq!(
        send_of(&phone).await.map(|(_, due)| due),
        Some(i64::MAX),
        "the phone keeps holding its send"
    );

    // Sent from the laptop: the phone drops its send.
    laptop
        .db
        .write(|conn| {
            conn.execute(
                "UPDATE pending_actions SET state = 'done' WHERE kind = 'send'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    assert_eq!(
        send_of(&phone).await.map(|(state, _)| state),
        Some("cancelled".into())
    );
    assert!(phone.scheduled_sends().await.unwrap().is_empty());
}

/// Schedule a draft, and return it. In a JMAP account it reached the mail
/// server as Email "E1".
async fn schedule(core: &Core, account: i64, send_at: i64) -> i64 {
    let draft = core
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: account,
            from: None,
            to: vec![Address {
                name: None,
                email: "alice@example.com".into(),
            }],
            cc: vec![],
            bcc: vec![],
            subject: "Monday plans".into(),
            body_text: "See you on Monday.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![],
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
    core.queue_send(QueueSendArgs {
        draft_id: draft,
        send_at: Some(send_at),
        remind_at: None,
    })
    .await
    .unwrap();
    core.db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET jmap_id = 'E1' WHERE id = ?1 AND account_id IN
                   (SELECT id FROM accounts WHERE mail_protocol = 'jmap')",
                rusqlite::params![draft],
            )?;
            conn.execute(
                "UPDATE pending_actions SET state = 'done' WHERE kind = 'save_draft'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    draft
}

/// A laptop and a phone that share an account, on which only the laptop is
/// signed in, with the laptop's id of the account.
async fn laptop_and_phone(
    server: &Server,
    dirs: [&std::path::Path; 2],
    account: PortableAccountConfig,
) -> (Core, Core, i64) {
    let laptop = start_core(dirs[0]).await;
    let phone = start_core(dirs[1]).await;
    let account = share_account(server, &laptop, &phone, account).await;
    (laptop, phone, account)
}

/// Have both devices sync, with an account on which only the laptop is signed
/// in. Returns the laptop's id of it.
async fn share_account(
    server: &Server,
    laptop: &Core,
    phone: &Core,
    account: PortableAccountConfig,
) -> i64 {
    laptop.import_account_configs(vec![account]).await.unwrap();
    let words = laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    phone
        .device_sync_recover(Some(server.url.clone()), words)
        .await
        .unwrap();
    phone.device_sync_run().await.unwrap();
    let account = laptop.list_accounts().await.unwrap()[0].id;
    laptop
        .db
        .write(move |conn| {
            flectar_mail_core::db::repo::accounts::set_sync_state(conn, account, "idle")
        })
        .await
        .unwrap();
    account
}

/// Give the phone's account the folder that keeps the laptop's messages.
async fn drafts_on(phone: &Core) {
    let account = phone.list_accounts().await.unwrap()[0].id;
    phone
        .db
        .write(move |conn| {
            let drafts = Some(roles::DRAFTS);
            flectar_mail_core::db::repo::folders::upsert(conn, account, "Drafts", None, drafts)?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The message that the phone shows of the laptop's send.
async fn shown_on(phone: &Core) -> i64 {
    phone
        .db
        .read(|conn| {
            let sql = "SELECT message_id FROM pending_actions WHERE kind = 'send'";
            Ok(conn.query_row(sql, [], |row| row.get(0))?)
        })
        .await
        .unwrap()
}

/// Have the phone delete the record of the one scheduled message, as an older
/// version of the app does when it removes the account.
async fn delete_as_an_older_version(phone: &Core) {
    phone
        .db
        .write(|conn| {
            let queued = conn.execute(
                "INSERT INTO device_sync_outbox
                   (record_id, base_seq, stamp_ms, stamp_counter, stamp_device, collection, schema)
                 SELECT record_id, seq, ?1, 0,
                        (SELECT own.record_id FROM device_sync_local own
                         JOIN device_sync_mirror m ON m.record_id = own.record_id
                         WHERE m.collection = 'device' AND m.body IS NOT NULL),
                        collection, 0
                 FROM device_sync_mirror WHERE collection = 'scheduled' AND body IS NOT NULL",
                [now_ms()],
            )?;
            assert_eq!(queued, 1);
            Ok(())
        })
        .await
        .unwrap();
}

/// The phone removes the account, and the laptop, which keeps it, hears so.
async fn remove_on_the_phone(laptop: &Core, phone: &Core) {
    let account = phone.list_accounts().await.unwrap()[0].id;
    phone.remove_account(account).await.unwrap();
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert_eq!(laptop.list_accounts().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduled_send_goes_out_although_another_device_removed_its_account() {
    let Some(server) = start_server().await else {
        return;
    };
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let paths = [dirs[0].path(), dirs[1].path()];
    let (laptop, phone, account) =
        laptop_and_phone(&server, paths, jmap_account("me@example.com")).await;
    let later = now_ms() + 3_600_000;
    let draft = schedule(&laptop, account, later).await;
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();

    remove_on_the_phone(&laptop, &phone).await;
    let scheduled = laptop.scheduled_sends().await.unwrap();
    assert_eq!(scheduled.len(), 1, "it waits for its time");

    // Its time comes near: the laptop claims it, and lets it go out.
    let send_at = now_ms() + 50_000;
    laptop
        .reschedule_send(scheduled[0].action_id, draft, send_at)
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    assert_eq!(send_of(&laptop).await, Some(("pending".into(), send_at)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_scheduled_after_another_device_removed_its_account_goes_out() {
    let Some(server) = start_server().await else {
        return;
    };
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let paths = [dirs[0].path(), dirs[1].path()];
    let (laptop, phone, account) =
        laptop_and_phone(&server, paths, jmap_account("me@example.com")).await;
    remove_on_the_phone(&laptop, &phone).await;

    let send_at = now_ms() + 50_000;
    schedule(&laptop, account, send_at).await;
    laptop.device_sync_run().await.unwrap();
    assert_eq!(send_of(&laptop).await, Some(("pending".into(), send_at)));
}

/// The phone cancels the laptop's message, and removes the account before it
/// told of that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_cancelled_on_a_device_that_then_removes_its_account_stays_cancelled() {
    let Some(server) = start_server().await else {
        return;
    };
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let paths = [dirs[0].path(), dirs[1].path()];
    let (laptop, phone, account) =
        laptop_and_phone(&server, paths, imap_account("me@example.com")).await;
    drafts_on(&phone).await;
    schedule(&laptop, account, now_ms() + 3_600_000).await;
    // The laptop puts the message in the record, then uploads it.
    laptop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    assert_eq!(phone.scheduled_sends().await.unwrap().len(), 1);

    let shown = shown_on(&phone).await;
    phone.cancel_scheduled_send(shown).await.unwrap();
    remove_on_the_phone(&laptop, &phone).await;
    assert_eq!(
        send_of(&laptop).await.map(|(state, _)| state),
        Some("cancelled".into())
    );
}

/// The phone has just started and hasn't read its sync keys yet.
#[test]
fn a_cancel_before_the_sync_keys_are_read_reaches_the_other_devices() {
    let credentials = [(); 2].map(|()| Arc::new(MemoryCredentials::default()));
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let start = async || {
        let laptop = start_core_with(dirs[0].path(), credentials[0].clone()).await;
        let phone = start_core_with(dirs[1].path(), credentials[1].clone()).await;
        (laptop, phone)
    };
    let first = runtime();
    let Some(server) = first.block_on(start_server()) else {
        return;
    };
    first.block_on(async {
        let (laptop, phone) = start().await;
        let config = imap_account("me@example.com");
        let account = share_account(&server, &laptop, &phone, config).await;
        drafts_on(&phone).await;
        schedule(&laptop, account, now_ms() + 3_600_000).await;
        laptop.device_sync_run().await.unwrap();
        laptop.device_sync_run().await.unwrap();
        phone.device_sync_run().await.unwrap();
        assert_eq!(phone.scheduled_sends().await.unwrap().len(), 1);
    });
    drop(first);

    runtime().block_on(async {
        let (laptop, phone) = start().await;
        let shown = shown_on(&phone).await;
        phone.cancel_scheduled_send(shown).await.unwrap();
        let account = phone.list_accounts().await.unwrap()[0].id;
        phone.remove_account(account).await.unwrap();
        for core in [&phone, &laptop] {
            core.notify_ui_ready();
            eventually(|| core.device_sync_status().state == DeviceSyncState::Idle).await;
            core.device_sync_run().await.unwrap();
        }
        assert_eq!(
            send_of(&laptop).await.map(|(state, _)| state),
            Some("cancelled".into())
        );
    });
}

/// The phone's version before didn't know archiving by date. It kept the
/// laptop's choice for the group, but not for itself.
#[test]
fn a_device_that_updates_later_takes_on_a_new_account_setting() {
    let credentials = [(); 2].map(|()| Arc::new(MemoryCredentials::default()));
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let start = async |device: usize| {
        start_core_with(dirs[device].path(), credentials[device].clone()).await
    };
    let archives_by = async |core: &Core| {
        let account = core.list_accounts().await.unwrap()[0].id;
        let config = core
            .db
            .read(move |conn| flectar_mail_core::db::repo::accounts::get_config(conn, account))
            .await
            .unwrap();
        let settings = config.unwrap().settings;
        (settings.archive_by, settings.archived_by_date)
    };
    let forget = async |core: &Core| {
        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET settings_json =
                       json_remove(settings_json, '$.archiveBy', '$.archivedByDate')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    };
    let by_month = (ArchiveBy::Month, true);
    let first = runtime();
    let Some(server) = first.block_on(start_server()) else {
        return;
    };
    first.block_on(async {
        let (laptop, phone) = (start(0).await, start(1).await);
        let config = imap_account("me@example.com");
        let account = share_account(&server, &laptop, &phone, config).await;
        laptop
            .db
            .write(move |conn| {
                use flectar_mail_core::db::repo::accounts;
                let mut settings = accounts::get_config(conn, account)?.unwrap().settings;
                (settings.archive_by, settings.archived_by_date) = by_month;
                accounts::set_settings(conn, account, &settings)
            })
            .await
            .unwrap();
        laptop.device_sync_run().await.unwrap();
        phone.device_sync_run().await.unwrap();
        assert_eq!(archives_by(&phone).await, by_month);
        forget(&phone).await;
    });
    drop(first);

    runtime().block_on(async {
        let (laptop, phone) = (start(0).await, start(1).await);
        assert_eq!(archives_by(&phone).await, by_month);
        // Had the start not managed it, Sync does before it sends anything.
        forget(&phone).await;
        for core in [&phone, &laptop] {
            core.notify_ui_ready();
            eventually(|| core.device_sync_status().state == DeviceSyncState::Idle).await;
            core.device_sync_run().await.unwrap();
        }
        assert_eq!(archives_by(&laptop).await, by_month);
        assert_eq!(archives_by(&phone).await, by_month);
    });
}

/// The phone's app is closed while the laptop updates and chooses how to
/// archive, so the phone hasn't heard of the choice when it updates.
#[test]
fn a_device_that_updates_after_its_app_was_closed_keeps_a_choice_made_elsewhere() {
    let credentials = [(); 2].map(|()| Arc::new(MemoryCredentials::default()));
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let start = async |device: usize| {
        start_core_with(dirs[device].path(), credentials[device].clone()).await
    };
    // Change the settings of the only account.
    let change = async |core: &Core, change: fn(&mut AccountSettings)| {
        let account = core.list_accounts().await.unwrap()[0].id;
        core.db
            .write(move |conn| {
                use flectar_mail_core::db::repo::accounts;
                let mut settings = accounts::get_config(conn, account)?.unwrap().settings;
                change(&mut settings);
                accounts::set_settings(conn, account, &settings)
            })
            .await
            .unwrap();
    };
    let first = runtime();
    let Some(server) = first.block_on(start_server()) else {
        return;
    };
    first.block_on(async {
        let (laptop, phone) = (start(0).await, start(1).await);
        share_account(&server, &laptop, &phone, imap_account("me@example.com")).await;
        // Neither the devices nor what they know of the group have the
        // setting yet, as with the version before.
        for core in [&laptop, &phone] {
            core.db
                .write(|conn| {
                    conn.execute_batch(
                        "UPDATE accounts SET settings_json =
                           json_remove(settings_json, '$.archiveBy', '$.archivedByDate');
                         UPDATE device_sync_mirror SET body = json_remove(body,
                           '$.settings.archiveBy', '$.settings.archivedByDate')
                         WHERE collection = 'account';",
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
        }
    });
    drop(first);

    let synced = async |core: &Core| {
        core.notify_ui_ready();
        eventually(|| core.device_sync_status().state == DeviceSyncState::Idle).await;
        core.device_sync_run().await.unwrap();
    };
    runtime().block_on(async {
        let laptop = start(0).await;
        change(&laptop, |settings| {
            settings.archive_by = ArchiveBy::Year;
            settings.archived_by_date = true;
        })
        .await;
        synced(&laptop).await;

        // The phone also has something of its own to send.
        let phone = start(1).await;
        change(&phone, |settings| settings.sender_name = Some("Ada".into())).await;
        synced(&phone).await;
        synced(&laptop).await;
        for core in [&laptop, &phone] {
            let account = core.list_accounts().await.unwrap()[0].id;
            let config = core
                .db
                .read(move |conn| flectar_mail_core::db::repo::accounts::get_config(conn, account))
                .await
                .unwrap();
            let settings = config.unwrap().settings;
            assert_eq!(settings.archive_by, ArchiveBy::Year);
            assert!(settings.archived_by_date);
            assert_eq!(settings.sender_name.as_deref(), Some("Ada"));
        }
    });
}

/// Both devices update from a version without favorites and get their first
/// one each before they sync again.
#[test]
fn the_first_favorites_of_two_updated_devices_join() {
    let credentials = [(); 2].map(|()| Arc::new(MemoryCredentials::default()));
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let start = async |device: usize| {
        start_core_with(dirs[device].path(), credentials[device].clone()).await
    };
    let first = runtime();
    let Some(server) = first.block_on(start_server()) else {
        return;
    };
    first.block_on(async {
        let (laptop, phone) = (start(0).await, start(1).await);
        share_account(&server, &laptop, &phone, imap_account("me@example.com")).await;
        // Neither the devices nor what they know of the group have favorites
        // yet, as with the version before.
        for core in [&laptop, &phone] {
            let account = core.list_accounts().await.unwrap()[0].id;
            core.db
                .write(move |conn| {
                    for path in ["Notes", "Travel"] {
                        flectar_mail_core::db::repo::folders::upsert(
                            conn,
                            account,
                            path,
                            Some("/"),
                            None,
                        )?;
                    }
                    let changed = conn.execute(
                        "UPDATE accounts SET settings_json =
                           json_remove(settings_json, '$.favoriteFolders')",
                        [],
                    )?;
                    assert_eq!(changed, 1);
                    let changed = conn.execute(
                        "UPDATE device_sync_mirror
                         SET body = json_remove(body, '$.settings.favoriteFolders')
                         WHERE collection = 'account'",
                        [],
                    )?;
                    assert_eq!(changed, 1);
                    Ok(())
                })
                .await
                .unwrap();
        }
    });
    drop(first);

    runtime().block_on(async {
        let (laptop, phone) = (start(0).await, start(1).await);
        for (core, path) in [(&laptop, "Notes"), (&phone, "Travel")] {
            let folders = core.list_folders(None).await.unwrap();
            let folder = folders.iter().find(|folder| folder.path == path).unwrap();
            core.set_favorite(Favorite::Folder(folder.id), true)
                .await
                .unwrap();
        }
        for core in [&laptop, &phone, &laptop] {
            core.notify_ui_ready();
            eventually(|| core.device_sync_status().state == DeviceSyncState::Idle).await;
            core.device_sync_run().await.unwrap();
        }
        for core in [&laptop, &phone] {
            let folders = core.list_folders(None).await.unwrap();
            let kept: Vec<_> = core
                .favorites()
                .await
                .unwrap()
                .into_iter()
                .map(|favorite| {
                    let shown = folders
                        .iter()
                        .find(|folder| favorite == Favorite::Folder(folder.id));
                    shown.unwrap().path.as_str()
                })
                .collect();
            assert_eq!(kept, ["Notes", "Travel"]);
        }
    });
}

/// An older version on the phone takes the laptop's message out of the group
/// as it removes the account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_that_an_older_version_deletes_with_its_account_goes_out() {
    let Some(server) = start_server().await else {
        return;
    };
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let paths = [dirs[0].path(), dirs[1].path()];
    let (laptop, phone, account) =
        laptop_and_phone(&server, paths, jmap_account("me@example.com")).await;
    let send_at = now_ms() + 3_600_000;
    schedule(&laptop, account, send_at).await;
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();

    delete_as_an_older_version(&phone).await;
    remove_on_the_phone(&laptop, &phone).await;
    assert_eq!(send_of(&laptop).await, Some(("pending".into(), send_at)));
}

/// The phone has this version and removes the account. The laptop, with an
/// older one, then deletes its own message for the group and holds it here
/// for good. Days later it is updated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_that_an_older_version_held_doesnt_go_out_days_late() {
    let Some(server) = start_server().await else {
        return;
    };
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let paths = [dirs[0].path(), dirs[1].path()];
    let (laptop, phone, account) =
        laptop_and_phone(&server, paths, jmap_account("me@example.com")).await;
    schedule(&laptop, account, now_ms() + 3_600_000).await;
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    remove_on_the_phone(&laptop, &phone).await;

    let days_ago = now_ms() - 3 * 86_400_000;
    laptop
        .db
        .write(move |conn| {
            let deleted = conn.execute(
                "UPDATE device_sync_mirror SET schema = NULL, body = NULL
                 WHERE collection = 'scheduled'",
                [],
            )?;
            assert_eq!(deleted, 1);
            conn.execute("UPDATE synced_sends SET send_at = ?1", [days_ago])?;
            Ok(())
        })
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert_eq!(
        send_of(&laptop).await.map(|(state, _)| state),
        Some("failed".into())
    );
    // The user hears that it may have gone out.
    assert_eq!(laptop.untold_uncertain_sends().await.unwrap().len(), 1);
}

/// Give the laptop's account a signature that new messages and replies start
/// with, a color, a snoozed conversation and a reminder for a message that
/// nobody has answered, and share them.
async fn furnish(laptop: &Core, account: i64) {
    let mut settings = laptop.get_settings().await.unwrap();
    settings.signature_list.push(Signature {
        id: "sig-work".into(),
        account_id: account,
        name: "Work".into(),
        html: "<p>Ada</p>".into(),
    });
    let defaults = SignatureDefaults {
        new_id: Some("sig-work".into()),
        reply_id: Some("sig-work".into()),
    };
    settings
        .signature_defaults
        .insert(account.to_string(), defaults);
    settings
        .account_colors
        .insert(account.to_string(), "#123456".into());
    laptop.set_settings(settings).await.unwrap();
    laptop
        .db
        .write(move |conn| {
            let inbox = flectar_mail_core::db::repo::folders::upsert(
                conn,
                account,
                "INBOX",
                None,
                Some(roles::INBOX),
            )?;
            conn.execute(
                "INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
                 VALUES (7, ?1, 'plans', 0, 1000)",
                [account],
            )?;
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
                 from_addr, date, is_read, is_automated, is_draft, is_outgoing)
                 VALUES (7, ?1, ?2, 7, 'plans@example.com', 'Plans', 'ann@example.com', 1000, 1,
                         0, 0, 0)",
                [account, inbox],
            )?;
            let later = now_ms() + 86_400_000;
            flectar_mail_core::db::repo::snoozes::set(conn, 7, account, later, Some(inbox))?;
            let sent = "sent@example.com";
            flectar_mail_core::db::repo::reply_reminders::set(conn, account, sent, later)?;
            Ok(())
        })
        .await
        .unwrap();
}

/// What a device has of an account's belongings: its signatures by id, the
/// ones new messages and replies start with, how many conversations are
/// snoozed for the group and in the lists here, and how many reminders wait.
#[derive(Debug, PartialEq)]
struct Belongings {
    signatures: Vec<String>,
    new: Option<String>,
    reply: Option<String>,
    snoozes: (i64, i64),
    reminders: i64,
}

async fn belongings(core: &Core) -> Belongings {
    let account = core.list_accounts().await.unwrap()[0].id;
    let settings = core.get_settings().await.unwrap();
    let defaults = settings.signature_defaults.get(&account.to_string());
    let (snoozes, reminders) = core
        .db
        .read(|conn| {
            let count = |table: &str| {
                let sql = format!("SELECT count(*) FROM {table}");
                conn.query_row(&sql, [], |row| row.get::<_, i64>(0))
            };
            let snoozes = (count("synced_snoozes")?, count("snoozes")?);
            Ok((snoozes, count("reply_reminders")?))
        })
        .await
        .unwrap();
    Belongings {
        new: defaults.and_then(|defaults| defaults.new_id.clone()),
        reply: defaults.and_then(|defaults| defaults.reply_id.clone()),
        signatures: settings
            .signature_list
            .into_iter()
            .map(|signature| signature.id)
            .collect(),
        snoozes,
        reminders,
    }
}

/// All that [`furnish`] made, with the conversation in the lists or not.
fn all_of_it(in_lists: i64) -> Belongings {
    Belongings {
        signatures: vec!["sig-work".into()],
        new: Some("sig-work".into()),
        reply: Some("sig-work".into()),
        snoozes: (1, in_lists),
        reminders: 1,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_belongs_to_an_account_stays_although_another_device_removed_it() {
    let Some(server) = start_server().await else {
        return;
    };
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let paths = [dirs[0].path(), dirs[1].path()];
    let (laptop, phone, account) =
        laptop_and_phone(&server, paths, imap_account("me@example.com")).await;
    furnish(&laptop, account).await;
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    assert_eq!(belongings(&phone).await, all_of_it(0));

    remove_on_the_phone(&laptop, &phone).await;
    assert_eq!(belongings(&laptop).await, all_of_it(1));
    // Nor do they go when the laptop next tells the group what changed.
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert_eq!(belongings(&laptop).await, all_of_it(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_stayed_with_an_account_is_shared_again_once_the_account_is() {
    let Some(server) = start_server().await else {
        return;
    };
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let paths = [dirs[0].path(), dirs[1].path()];
    let (laptop, phone, account) =
        laptop_and_phone(&server, paths, imap_account("me@example.com")).await;
    furnish(&laptop, account).await;
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    remove_on_the_phone(&laptop, &phone).await;

    phone
        .import_account_configs(vec![imap_account("me@example.com")])
        .await
        .unwrap();
    phone.device_sync_run().await.unwrap();
    // The laptop hears of the account, then shares what it kept.
    laptop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    assert_eq!(belongings(&laptop).await, all_of_it(1));
    assert_eq!(belongings(&phone).await, all_of_it(0));
    let settings = phone.get_settings().await.unwrap();
    let colors: Vec<_> = settings.account_colors.into_values().collect();
    assert_eq!(colors, ["#123456"]);

    // A signature that somebody deletes goes everywhere, as before.
    let mut settings = phone.get_settings().await.unwrap();
    settings.signature_list.clear();
    settings.signature_defaults.clear();
    phone.set_settings(settings).await.unwrap();
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    let left = belongings(&laptop).await;
    assert_eq!(
        (left.signatures, left.new, left.reply),
        (vec![], None, None)
    );
}

/// An IMAP account keeps its drafts on the device that wrote them, so a send
/// scheduled there carries the message in its record, and another device
/// keeps it as a draft, ready to send it. The account's servers are never
/// reached.
#[tokio::test(flavor = "multi_thread")]
async fn an_imap_message_scheduled_on_one_device_waits_on_the_other() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let phone = start_core(phone_dir.path()).await;
    laptop
        .import_account_configs(vec![imap_account("me@example.com")])
        .await
        .unwrap();
    let words = laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    phone
        .device_sync_recover(Some(server.url.clone()), words)
        .await
        .unwrap();
    phone.device_sync_run().await.unwrap();
    let laptop_account = laptop.list_accounts().await.unwrap()[0].id;
    let phone_account = phone.list_accounts().await.unwrap()[0].id;
    for (core, account) in [(&laptop, laptop_account), (&phone, phone_account)] {
        core.db
            .write(move |conn| {
                flectar_mail_core::db::repo::folders::upsert(
                    conn,
                    account,
                    "Drafts",
                    None,
                    Some(roles::DRAFTS),
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let draft = laptop
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: laptop_account,
            from: None,
            to: vec![Address {
                name: None,
                email: "alice@example.com".into(),
            }],
            cc: vec![],
            bcc: vec![Address {
                name: None,
                email: "boss@example.com".into(),
            }],
            subject: "Monday plans".into(),
            body_text: "See you on Monday.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![],
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
    let send_at = now_ms() + 3_600_000;
    laptop
        .queue_send(QueueSendArgs {
            draft_id: draft,
            send_at: Some(send_at),
            remind_at: None,
        })
        .await
        .unwrap();
    // The laptop puts the message in the record, then uploads it.
    laptop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();

    let scheduled = phone.scheduled_sends().await.unwrap();
    assert_eq!(scheduled.len(), 1, "it shows in the phone's Scheduled view");
    assert_eq!(scheduled[0].send_at, send_at);
    let (state, due) = send_of(&phone).await.unwrap();
    assert_eq!(state, "pending");
    assert_eq!(due, i64::MAX, "held until the phone's claim holds");
    let (subject, bcc): (String, String) = phone
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT subject, bcc_json FROM messages WHERE account_id = ?1 AND is_draft = 1",
                [phone_account],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(subject, "Monday plans");
    assert!(bcc.contains("boss@example.com"), "{bcc}");

    // Moved on the phone: only its time changes. The laptop's message goes
    // out then, not the phone's copy of it.
    let (phone_action, phone_draft): (i64, i64) = phone
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT id, message_id FROM pending_actions
                 WHERE kind = 'send' ORDER BY id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    let moved = send_at + 3_600_000;
    let mut events = phone.bus.subscribe();
    phone
        .reschedule_send(phone_action, phone_draft, moved)
        .await
        .unwrap();
    // The phone's own windows hear of the new time at once (#1397).
    let phone_thread: i64 = phone
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT thread_id FROM messages WHERE id = ?1",
                [phone_draft],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
            event,
            CoreEvent::MailUpdated { thread_ids } if thread_ids == [phone_thread]
        ))
    );
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert_eq!(laptop.scheduled_sends().await.unwrap()[0].send_at, moved);
    let laptop_id = laptop
        .device_sync_status()
        .devices
        .into_iter()
        .find(|device| device.this_device)
        .unwrap()
        .id;
    let origin: String = phone
        .db
        .read(|conn| Ok(conn.query_row("SELECT origin FROM synced_sends", [], |row| row.get(0))?))
        .await
        .unwrap();
    assert_eq!(origin, laptop_id, "it stays the laptop's message");
    let payload: String = phone
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT payload FROM pending_actions WHERE id = ?1",
                [phone_action],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    let payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["asIs"], true, "sent as the laptop made it");

    // Sync turned off on the laptop: the message goes out from there at its
    // time, and the phone forgets it.
    laptop.device_sync_turn_off().await.unwrap();
    assert_eq!(
        send_of(&laptop).await.unwrap(),
        ("pending".to_owned(), moved)
    );
    phone.device_sync_run().await.unwrap();
    assert!(phone.scheduled_sends().await.unwrap().is_empty());
    assert_eq!(send_of(&phone).await.unwrap().0, "cancelled");
}

/// An IMAP message too large for its record goes into a file in Flectar Mail
/// Sync's storage, sealed. Other devices show it from the preview the record
/// carries, and the one that sends it fetches it first: here the phone, once
/// the laptop that scheduled it is lost and removed from the group.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_imap_message_waits_in_a_file_until_a_device_sends_it() {
    let files = tempfile::tempdir().unwrap();
    let files_dir = files.path().to_str().unwrap().to_owned();
    let Some(server) = start_server_with(&[("FLECTAR_MAIL_SYNC_FILES_DIR", &files_dir)]).await
    else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let phone = start_core(phone_dir.path()).await;
    laptop
        .import_account_configs(vec![imap_account("me@example.com")])
        .await
        .unwrap();
    let words = laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    phone
        .device_sync_recover(Some(server.url.clone()), words)
        .await
        .unwrap();
    phone.device_sync_run().await.unwrap();
    let laptop_account = laptop.list_accounts().await.unwrap()[0].id;
    let phone_account = phone.list_accounts().await.unwrap()[0].id;
    for (core, account) in [(&laptop, laptop_account), (&phone, phone_account)] {
        core.db
            .write(move |conn| {
                flectar_mail_core::db::repo::folders::upsert(
                    conn,
                    account,
                    "Drafts",
                    None,
                    Some(roles::DRAFTS),
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    // A draft with a 300 KB attachment.
    let attachment_dir = tempfile::tempdir().unwrap();
    let attachment = attachment_dir.path().join("plans.bin");
    let content: Vec<u8> = (0..300_000u32).map(|index| (index % 251) as u8).collect();
    std::fs::write(&attachment, &content).unwrap();
    let draft = laptop
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: laptop_account,
            from: None,
            to: vec![Address {
                name: None,
                email: "alice@example.com".into(),
            }],
            cc: vec![],
            bcc: vec![],
            subject: "Monday plans".into(),
            body_text: "The plans are attached.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![DraftAttachmentIn {
                file_path: attachment.to_string_lossy().into_owned(),
                filename: "plans.bin".into(),
                mime_type: None,
            }],
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
    let send_at = now_ms() + 3_600_000;
    laptop
        .queue_send(QueueSendArgs {
            draft_id: draft,
            send_at: Some(send_at),
            remind_at: None,
        })
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();

    // The server holds one sealed file.
    let stored: Vec<Vec<u8>> = std::fs::read_dir(files.path())
        .unwrap()
        .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
        .collect();
    assert_eq!(stored.len(), 1);
    assert!(stored[0].len() > 300_000);
    assert!(
        !stored[0]
            .windows(100)
            .any(|window| window == &content[1000..1100])
    );

    // The phone shows it from its preview, without fetching it.
    phone.device_sync_run().await.unwrap();
    let scheduled = phone.scheduled_sends().await.unwrap();
    assert_eq!(scheduled.len(), 1, "it shows in the phone's Scheduled view");
    let subject: String = phone
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT subject FROM messages WHERE account_id = ?1 AND is_draft = 1",
                [phone_account],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(subject, "Monday plans");
    let carried = || async {
        phone
            .db
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT file, mime FROM synced_sends", [], |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<Vec<u8>>>(1)?,
                        ))
                    })?,
                )
            })
            .await
            .unwrap()
    };
    let (file, mime) = carried().await;
    assert!(file.is_some());
    assert!(mime.is_none(), "fetched only to send it");

    // Moved to later on the laptop: shared again as it is now, and the file
    // stored before goes.
    let names = || -> Vec<std::ffi::OsString> {
        std::fs::read_dir(files.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect()
    };
    let before = names();
    laptop
        .queue_send(QueueSendArgs {
            draft_id: draft,
            send_at: Some(send_at + 3_600_000),
            remind_at: None,
        })
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    let after = names();
    assert_eq!(after.len(), 1, "one file: {after:?}");
    assert_ne!(after, before);
    phone.device_sync_run().await.unwrap();
    let (moved, _) = carried().await;
    assert!(moved.is_some());
    assert_ne!(moved, file, "the phone has the new file");
    let scheduled = phone.scheduled_sends().await.unwrap();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].send_at, send_at + 3_600_000);

    // The laptop is lost, and removed from the phone. "Send now" there: it
    // claims the send, and fetches the message before sending it.
    let lost = phone
        .device_sync_status()
        .devices
        .into_iter()
        .find(|device| !device.this_device)
        .unwrap();
    phone.device_sync_remove_device(lost.id).await.unwrap();
    assert!(phone.send_now(scheduled[0].action_id).await.unwrap());
    for _ in 0..3 {
        phone.device_sync_run().await.unwrap();
    }
    let (_, mime) = carried().await;
    let mime = mime.expect("fetched to send it");
    assert!(String::from_utf8_lossy(&mime).contains("plans.bin"));
    assert!(mime.len() > 300_000);
    let (state, due) = send_of(&phone).await.unwrap();
    assert!(
        state != "pending" || due != i64::MAX,
        "its send started: {state} {due}"
    );

    // Found again, the laptop hears it was removed, from the server alone.
    // It keeps its send, as when the server can't be reached: due past its
    // time, it goes out only if the mail server shows the phone didn't send
    // it.
    laptop.device_sync_run().await.unwrap();
    assert_eq!(laptop.device_sync_status().state, DeviceSyncState::Removed);
    let (state, due) = send_of(&laptop).await.unwrap();
    assert_eq!(state, "pending");
    assert!(due >= send_at, "not before its time: {due}");
}

/// A device that joins keeps the passwords of the accounts it already had
/// until the user shares them: a code typed in at someone else's request
/// must not hand them over.
#[tokio::test(flavor = "multi_thread")]
async fn a_joining_device_keeps_its_own_sign_ins_until_asked() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop_keys = Arc::new(MemoryCredentials::default());
    let phone_keys = Arc::new(MemoryCredentials::default());
    let laptop = start_core_with(laptop_dir.path(), laptop_keys.clone()).await;
    let phone = start_core_with(phone_dir.path(), phone_keys.clone()).await;
    laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    assert!(laptop.device_sync_run().await.unwrap());

    // Signed in on the phone before it joins.
    phone
        .import_account_configs(vec![imap_account("me@example.com")])
        .await
        .unwrap();
    let account = phone.list_accounts().await.unwrap()[0].id;
    let password = "correct-horse-battery-7";
    phone_keys.store(account, Slot::Password, password).unwrap();
    phone
        .db
        .write(move |conn| {
            flectar_mail_core::db::repo::accounts::set_sync_state(conn, account, "idle")
        })
        .await
        .unwrap();

    join_with_code(&laptop, &phone, &server.url).await;
    for _ in 0..2 {
        phone.device_sync_run().await.unwrap();
        laptop.device_sync_run().await.unwrap();
    }
    // The account reaches the laptop; its password stays on the phone.
    let arrived = laptop.list_accounts().await.unwrap();
    assert_eq!(arrived.len(), 1);
    assert!(laptop_keys.load(arrived[0].id, Slot::Password).is_err());
    assert!(phone.device_sync_status().held_sign_ins);

    // Shared once the user says so.
    phone.device_sync_share_held_sign_ins().await.unwrap();
    assert!(!phone.device_sync_status().held_sign_ins);
    for _ in 0..2 {
        phone.device_sync_run().await.unwrap();
        laptop.device_sync_run().await.unwrap();
    }
    assert_eq!(
        laptop_keys.load(arrived[0].id, Slot::Password).unwrap(),
        password
    );
}

/// Whether `needle` appears in any of the database's files.
fn database_holds(dir: &std::path::Path, needle: &[u8]) -> bool {
    let db = Paths::for_tests(dir).db_file();
    ["", "-wal", "-shm"].iter().any(|suffix| {
        let mut path = db.clone().into_os_string();
        path.push(suffix);
        std::fs::read(&path).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
    })
}

/// With the recovery code alone, a new device has its accounts signed in:
/// their passwords travel end-to-end encrypted, straight into its credential
/// store, and never sit readable in either device's database.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_device_has_its_accounts_signed_in() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let phone_dir = tempfile::tempdir().unwrap();
    let laptop_keys = Arc::new(MemoryCredentials::default());
    let phone_keys = Arc::new(MemoryCredentials::default());
    let laptop = start_core_with(laptop_dir.path(), laptop_keys.clone()).await;
    let phone = start_core_with(phone_dir.path(), phone_keys.clone()).await;

    // Signed in on the laptop.
    laptop
        .import_account_configs(vec![imap_account("me@example.com")])
        .await
        .unwrap();
    let account = laptop.list_accounts().await.unwrap()[0].id;
    let password = "correct-horse-battery-7";
    laptop_keys
        .store(account, Slot::Password, password)
        .unwrap();
    laptop
        .db
        .write(move |conn| {
            flectar_mail_core::db::repo::accounts::set_sync_state(conn, account, "idle")
        })
        .await
        .unwrap();
    let words = laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();

    // A new phone, with the recovery code alone.
    phone
        .device_sync_recover(Some(server.url.clone()), words)
        .await
        .unwrap();
    phone.device_sync_run().await.unwrap();
    phone.device_sync_run().await.unwrap();
    let arrived = phone.list_accounts().await.unwrap();
    assert_eq!(arrived.len(), 1);
    assert_eq!(
        phone_keys.load(arrived[0].id, Slot::Password).unwrap(),
        password,
        "in the phone's credential store"
    );
    assert_ne!(arrived[0].sync_state, "needs_reauth", "it syncs at once");

    // Nowhere readable but the credential stores.
    for dir in [laptop_dir.path(), phone_dir.path()] {
        assert!(!database_holds(dir, password.as_bytes()));
    }

    // A new password on the phone reaches the laptop, as saving it in the
    // account editor does after the server accepts it.
    let phone_account = arrived[0].id;
    phone_keys
        .store(phone_account, Slot::Password, "new-password-8")
        .unwrap();
    phone
        .db
        .write(move |conn| flectar_mail_core::db::repo::sign_ins::mark_fresh(conn, phone_account))
        .await
        .unwrap();
    phone.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    assert_eq!(
        laptop_keys.load(account, Slot::Password).unwrap(),
        "new-password-8"
    );
}

/// App keys entered in Sign-in settings reach the user's other devices of
/// the same kind, and a change or a clearing on any of them follows.
#[tokio::test(flavor = "multi_thread")]
async fn app_keys_follow_the_user_to_devices_of_the_same_kind() {
    let Some(server) = start_server().await else {
        return;
    };
    let laptop_dir = tempfile::tempdir().unwrap();
    let desktop_dir = tempfile::tempdir().unwrap();
    let laptop = start_core(laptop_dir.path()).await;
    let desktop = start_core(desktop_dir.path()).await;

    let google = "1234-example.apps.googleusercontent.com";
    let microsoft = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
    laptop
        .set_oauth_apps(
            Some((google.into(), "google-secret".into())),
            Some(microsoft.into()),
        )
        .await
        .unwrap();
    let words = laptop
        .device_sync_turn_on(Some(server.url.clone()))
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();

    // Another computer, with the recovery code alone.
    desktop
        .device_sync_recover(Some(server.url.clone()), words)
        .await
        .unwrap();
    desktop.device_sync_run().await.unwrap();
    desktop.device_sync_run().await.unwrap();
    let settings = desktop.get_settings().await.unwrap();
    assert_eq!(settings.google_client_id, google);
    assert_eq!(settings.google_client_secret, "google-secret");
    assert_eq!(settings.ms_client_id, microsoft);

    // A new Microsoft key on the second computer reaches the first, and
    // the Google keys stay as they are.
    let replaced = "1a2b3c4d-5e6f-7a8b-9c0d-e1f2a3b4c5d6";
    desktop
        .set_oauth_apps(None, Some(replaced.into()))
        .await
        .unwrap();
    desktop.device_sync_run().await.unwrap();
    laptop.device_sync_run().await.unwrap();
    let settings = laptop.get_settings().await.unwrap();
    assert_eq!(settings.ms_client_id, replaced);
    assert_eq!(settings.google_client_id, google);

    // Cleared on the first, cleared on the second.
    laptop
        .set_oauth_apps(Some((String::new(), String::new())), None)
        .await
        .unwrap();
    laptop.device_sync_run().await.unwrap();
    desktop.device_sync_run().await.unwrap();
    let settings = desktop.get_settings().await.unwrap();
    assert_eq!(settings.google_client_id, "");
    assert_eq!(settings.google_client_secret, "");
    assert_eq!(settings.ms_client_id, replaced);
}
