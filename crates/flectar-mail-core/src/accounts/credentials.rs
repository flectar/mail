//! Secrets live in the platform credential service and never in SQLite.
//! Desktop builds use the system keychain; mobile hosts inject their own
//! `CredentialStore`. Debug builds may explicitly inject a plaintext file
//! backend for isolated development containers; release builds never enable
//! that backend.

use crate::error::{CoreError, Result};
use std::borrow::Cow;
use std::sync::Arc;

#[cfg(any(test, debug_assertions))]
mod development_file;
#[cfg(any(test, debug_assertions))]
pub use development_file::DevelopmentFileCredentialStore;
#[cfg(desktop)]
mod system;
#[cfg(desktop)]
pub use system::SystemCredentialStore;
#[cfg(desktop)]
mod migrating;
#[cfg(desktop)]
mod sealed_file;
#[cfg(desktop)]
pub use migrating::MigratingCredentialStore;
#[cfg(desktop)]
mod portal;
#[cfg(desktop)]
mod prompts;
#[cfg(desktop)]
pub use portal::{PortalCredentialStore, PortalSecret};
#[cfg(desktop)]
pub use sealed_file::SealedFileCredentialStore;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slot {
    Password,
    RefreshToken,
    AccessToken,
    /// OAuth application registration that issued this account's refresh
    /// token. Keeping it per-account prevents a later custom-app override from
    /// invalidating accounts connected with the bundled registration.
    OAuthClientId,
    OAuthClientSecret,
    /// Versioned, atomically replaced OAuth refresh token and application
    /// registration. The older individual OAuth slots remain readable for
    /// migration and are removed when an account is deleted.
    OAuthBundle,
    /// App-level AI API key (stored under account id 0).
    AiApiKey,
    /// App password of an account's one CalDAV server, from before an
    /// account could sync several. `caldav::task::move_secret` re-files it
    /// under its connection.
    AccountCaldavPassword,
    /// The app password of the CalDAV connection with this id. Google and
    /// Microsoft connections ride the account's OAuth tokens instead.
    CaldavPassword(i64),
    /// The address of the calendar subscription with this `address_key`,
    /// under account id 0 as it belongs to no account. Whoever has the
    /// address can read the calendar.
    CalendarSubscription(i64),
    /// CardDAV app password. Kept separate because a user may configure
    /// different DAV providers for calendars and contacts.
    CarddavPassword,
    /// This device's Flectar Mail Sync keys (stored under account id 0).
    DeviceSync,
    /// The Flectar Mail Sync servers this device had a free trial on, so a
    /// group it starts there again begins without one (stored under account
    /// id 0). Not a secret: the credential store keeps it because it outlives
    /// the app's own data where the platform allows.
    SyncTrial,
    /// The app password of the storage service with this id that files go by link from,
    /// kept under account id 0 as the service belongs to no account.
    LinkServicePassword(i64),
    /// The keys of the translation services (#240), under account id 0.
    /// Each service keeps its own, so switching services keeps them. A model
    /// uses the AI server's key.
    DeeplKey,
    MicrosoftTranslateKey,
    GoogleTranslateKey,
    LibreTranslateKey,
    /// The password of a proxy (#250): the app's under account id 0, and an
    /// account's own proxy under the account.
    ProxyPassword,
    /// The password of an account's SMTP server, when it signs in with its
    /// own username (#252).
    SmtpPassword,
}

impl Slot {
    /// The secret's stable name within its account.
    pub fn key(&self) -> Cow<'static, str> {
        match self {
            Slot::Password => "password".into(),
            Slot::RefreshToken => "refresh_token".into(),
            Slot::AccessToken => "access_token".into(),
            Slot::OAuthClientId => "oauth_client_id".into(),
            Slot::OAuthClientSecret => "oauth_client_secret".into(),
            Slot::OAuthBundle => "oauth_bundle".into(),
            Slot::AiApiKey => "ai_api_key".into(),
            Slot::AccountCaldavPassword => "caldav_password".into(),
            Slot::CaldavPassword(connection_id) => {
                format!("caldav_password:{connection_id}").into()
            }
            Slot::CalendarSubscription(address_key) => {
                format!("calendar_subscription:{address_key}").into()
            }
            Slot::CarddavPassword => "carddav_password".into(),
            Slot::DeviceSync => "device_sync".into(),
            Slot::SyncTrial => "sync_trial".into(),
            Slot::LinkServicePassword(service_id) => {
                format!("link_service_password:{service_id}").into()
            }
            Slot::DeeplKey => "deepl_key".into(),
            Slot::MicrosoftTranslateKey => "microsoft_translate_key".into(),
            Slot::GoogleTranslateKey => "google_translate_key".into(),
            Slot::LibreTranslateKey => "libretranslate_key".into(),
            Slot::ProxyPassword => "proxy_password".into(),
            Slot::SmtpPassword => "smtp_password".into(),
        }
    }
}

/// The slots of an account, or of the app itself under account id 0, that
/// `delete_all` deletes in a store that can't list its entries, as the desktops'
/// keyrings and HarmonyOS's Asset Store. Those that are named by an id of their
/// own are noted and deleted by [`crate::removal_notes`].
pub const WITHOUT_ID: [Slot; 17] = [
    Slot::Password,
    Slot::RefreshToken,
    Slot::AccessToken,
    Slot::OAuthClientId,
    Slot::OAuthClientSecret,
    Slot::OAuthBundle,
    Slot::AiApiKey,
    Slot::AccountCaldavPassword,
    Slot::CarddavPassword,
    Slot::DeviceSync,
    Slot::SyncTrial,
    Slot::DeeplKey,
    Slot::MicrosoftTranslateKey,
    Slot::GoogleTranslateKey,
    Slot::LibreTranslateKey,
    Slot::ProxyPassword,
    Slot::SmtpPassword,
];

/// Platform-owned secret persistence. Implementations must be durable across
/// process death and must never put secret material in SQLite or logs.
pub trait CredentialStore: Send + Sync {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()>;
    fn load(&self, account_id: i64, slot: Slot) -> Result<String>;
    fn delete(&self, account_id: i64, slot: Slot) -> Result<()>;
    /// Remove the account's secrets. A backend that cannot enumerate its
    /// entries removes the fixed slots; callers delete each
    /// [`Slot::CaldavPassword`], [`Slot::CalendarSubscription`] and
    /// [`Slot::LinkServicePassword`] by its id.
    fn delete_all(&self, account_id: i64) -> Result<()>;

    /// The user did something that needs a credential, so a prompt they
    /// dismissed may come up again. Until then a keyring they left closed fails
    /// each call without asking. Never waits for a prompt that is open.
    fn ask_again(&self) {}

    /// Whether a call can bring back a prompt the user dismissed even without
    /// [`Self::ask_again`], so that nothing may call again and again by itself.
    fn repeats_prompts(&self) -> bool {
        false
    }

    /// Verify that this backend can complete a write/read/delete cycle before
    /// an external OAuth grant or a remote account check begins.
    fn check_available(&self) -> Result<()> {
        self.ask_again();
        static PROBE_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        let _guard = PROBE_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let account_id = i64::MIN;
        let secret = "flectar-credential-probe-v1";
        self.store(account_id, Slot::Password, secret)
            .map_err(as_unavailable)?;
        let loaded = self.load(account_id, Slot::Password);
        let deleted = self.delete(account_id, Slot::Password);

        let loaded = loaded.map_err(as_unavailable)?;
        deleted.map_err(as_unavailable)?;
        if loaded != secret {
            return Err(CoreError::CredentialStoreUnavailable(
                "credential verification returned different data".into(),
            ));
        }
        Ok(())
    }
}

fn as_unavailable(error: CoreError) -> CoreError {
    match error {
        CoreError::CredentialStoreUnavailable(_) => error,
        other => CoreError::CredentialStoreUnavailable(other.to_string()),
    }
}

pub type CredentialStoreHandle = Arc<dyn CredentialStore>;

/// For hosts that have not integrated secure storage yet. Every operation
/// fails, so account setup reports the gap instead of persisting secrets
/// anywhere else.
#[derive(Debug, Default)]
pub struct UnavailableCredentialStore;

impl UnavailableCredentialStore {
    fn error() -> CoreError {
        CoreError::CredentialStoreUnavailable(
            "this platform host does not provide secure credential storage".into(),
        )
    }
}

impl CredentialStore for UnavailableCredentialStore {
    fn store(&self, _: i64, _: Slot, _: &str) -> Result<()> {
        Err(Self::error())
    }

    fn load(&self, _: i64, _: Slot) -> Result<String> {
        Err(Self::error())
    }

    fn delete(&self, _: i64, _: Slot) -> Result<()> {
        Err(Self::error())
    }

    fn delete_all(&self, _: i64) -> Result<()> {
        Err(Self::error())
    }
}

/// Whether `error` says the store holds nothing for that slot, as opposed to
/// a store that is locked or can't be reached right now.
pub(crate) fn is_missing(error: &CoreError) -> bool {
    matches!(error, CoreError::Auth(message) if message == "no stored credential")
}

pub async fn store_async(
    store: CredentialStoreHandle,
    account_id: i64,
    slot: Slot,
    secret: String,
) -> Result<()> {
    tokio::task::spawn_blocking(move || store.store(account_id, slot, &secret))
        .await
        .map_err(|e| CoreError::Other(e.to_string()))?
}

pub async fn load_async(
    store: CredentialStoreHandle,
    account_id: i64,
    slot: Slot,
) -> Result<String> {
    tokio::task::spawn_blocking(move || store.load(account_id, slot))
        .await
        .map_err(|e| CoreError::Other(e.to_string()))?
}

pub async fn delete_all_async(store: CredentialStoreHandle, account_id: i64) -> Result<()> {
    tokio::task::spawn_blocking(move || store.delete_all(account_id))
        .await
        .map_err(|e| CoreError::Other(e.to_string()))?
}

pub async fn delete_async(store: CredentialStoreHandle, account_id: i64, slot: Slot) -> Result<()> {
    tokio::task::spawn_blocking(move || store.delete(account_id, slot))
        .await
        .map_err(|e| CoreError::Other(e.to_string()))?
}

pub async fn check_available_async(store: CredentialStoreHandle) -> Result<()> {
    tokio::task::spawn_blocking(move || store.check_available())
        .await
        .map_err(|e| CoreError::Other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The credentials, and how often it was told that the user needs one.
    #[derive(Default)]
    struct MemoryStore(
        std::sync::Mutex<std::collections::HashMap<(i64, Slot), String>>,
        AtomicUsize,
    );

    impl CredentialStore for MemoryStore {
        fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .insert((account_id, slot), secret.into());
            Ok(())
        }

        fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
            self.0
                .lock()
                .unwrap()
                .get(&(account_id, slot))
                .cloned()
                .ok_or_else(|| CoreError::Auth("no stored credential".into()))
        }

        fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
            self.0.lock().unwrap().remove(&(account_id, slot));
            Ok(())
        }

        fn delete_all(&self, account_id: i64) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .retain(|(id, _), _| *id != account_id);
            Ok(())
        }

        fn ask_again(&self) {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// What the app also does by itself must not bring back a keyring prompt
    /// that the user dismissed (#1349).
    #[tokio::test]
    async fn only_what_the_user_asks_for_asks_again() {
        let directory = tempfile::tempdir().unwrap();
        let memory = Arc::new(MemoryStore::default());
        let core = crate::Core::start_mail_ui_with_credentials(
            crate::config::Paths::for_tests(directory.path()),
            memory.clone(),
        )
        .await
        .unwrap();
        let asked = || memory.1.swap(0, Ordering::Relaxed);
        assert_eq!(asked(), 0, "a start");
        // The reader fetches the pictures of a message, and an opened folder
        // is checked for new mail.
        let _ = core.get_attachment(1).await;
        let _ = core.check_folder(1).await;
        // Settings lists the languages of the translation service.
        let _ = core.translation_targets().await;
        assert_eq!(asked(), 0);

        let _ = core.sync_accounts(None).await;
        assert_eq!(asked(), 1, "a check for mail");
        core.sync_calendars_now().await;
        assert_eq!(asked(), 1, "a check of the calendars");
        core.sync_contacts_now().await;
        assert_eq!(asked(), 1, "a check of the contacts");
        let _ = core.send_now(1).await;
        assert_eq!(asked(), 1, "a send");
        let _ = check_available_async(memory.clone()).await;
        assert_eq!(asked(), 1, "a sign-in");
        let _ = core.check_translation_service().await;
        assert_eq!(asked(), 1, "a translation service that is saved");
        core.ask_for_credentials_again();
        assert_eq!(asked(), 1, "an attachment the user opened");
    }

    #[tokio::test]
    async fn unavailable_store_reports_the_missing_backend() {
        let store: CredentialStoreHandle = Arc::new(UnavailableCredentialStore);
        assert!(matches!(
            check_available_async(store.clone()).await,
            Err(CoreError::CredentialStoreUnavailable(_))
        ));
        assert!(
            store_async(store.clone(), 1, Slot::Password, "secret".into())
                .await
                .is_err()
        );
        assert!(load_async(store, 1, Slot::Password).await.is_err());
    }

    #[tokio::test]
    async fn injected_store_contract_round_trips_and_deletes_an_account() {
        let memory = Arc::new(MemoryStore::default());
        let store: CredentialStoreHandle = memory.clone();
        check_available_async(store.clone()).await.unwrap();
        assert!(memory.0.lock().unwrap().is_empty());
        store_async(store.clone(), 9, Slot::Password, "secret".into())
            .await
            .unwrap();
        store_async(store.clone(), 10, Slot::Password, "other".into())
            .await
            .unwrap();
        assert_eq!(
            load_async(store.clone(), 9, Slot::Password).await.unwrap(),
            "secret"
        );
        delete_all_async(store.clone(), 9).await.unwrap();
        assert!(load_async(store.clone(), 9, Slot::Password).await.is_err());
        assert_eq!(
            load_async(store, 10, Slot::Password).await.unwrap(),
            "other"
        );
    }
}
