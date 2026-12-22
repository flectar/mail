//! Where a sandboxed app keeps credentials.
//!
//! The app asks the Secret portal for the secret the desktop's keyring keeps
//! for it, and seals the profile's credentials in a file with a key derived
//! from that secret. Credentials an older version kept in the keyring move
//! into the file as they are used.
//!
//! When the portal gives no secret, the keyring is used directly over the
//! Secret Service, which the sandbox has to allow. Desktops without a portal
//! backend, such as sway, need this, and so does GNOME Keyring's backend while
//! there is no default keyring, because it refuses until the login after one
//! is made. The backends ask the user to unlock a locked keyring, so a refusal
//! while it is locked is reported instead of asking again. Credentials sealed
//! in an earlier session can't be read without the portal's secret, so then
//! the failure is reported too. The portal is asked on first use rather than
//! at startup, because the keyring may first have to be unlocked.
//!
//! The portal promises that the secret never changes, but KWallet before
//! Frameworks 6.30 answers with a new one it doesn't keep when the user leaves
//! the wallet closed, and 6.2 did so for a wallet another app had opened. What
//! is sealed with such a secret is lost, so before the file is created the
//! portal is asked twice, and only a secret it gives both times is used. An
//! existing file needs no second answer, as only its own secret opens it.

use super::sealed_file::wipe;
use super::{CredentialStore, MigratingCredentialStore, SealedFileCredentialStore, Slot};
use crate::error::{CoreError, Result};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

/// What the Secret portal answered.
pub enum PortalSecret {
    /// The secret the desktop's keyring keeps for the app.
    Secret(Vec<u8>),
    /// The desktop has no Secret portal backend.
    NoPortal(String),
    /// The portal answered without a secret.
    Refused(String),
}

type RetrieveSecret = dyn Fn() -> Result<PortalSecret> + Send + Sync;
type KeyringLocked = dyn Fn() -> Result<bool> + Send + Sync;
type Sealed = std::result::Result<SealedFileCredentialStore, Unsealed>;

const WALLET_CLOSED: &str = "the Secret portal gave a new secret each time, as KWallet does while \
    the wallet is closed; try again and open the wallet when asked";

pub struct PortalCredentialStore {
    sealed: PathBuf,
    keyring: Arc<dyn CredentialStore>,
    /// What the user can run to let the app reach the keyring.
    grant_keyring: &'static str,
    portal: Box<RetrieveSecret>,
    keyring_locked: Box<KeyringLocked>,
    chosen: Mutex<Option<Arc<dyn CredentialStore>>>,
}

/// Why the portal gave no secret to seal with.
enum Unsealed {
    NoPortal(String),
    Refused(String),
    /// A new one each time.
    Changing,
}

impl Unsealed {
    fn reason(&self) -> String {
        match self {
            Self::NoPortal(_) => "Your desktop has no Secret portal".into(),
            Self::Refused(detail) => format!("The Secret portal gave no secret ({detail})"),
            Self::Changing => "The Secret portal gave a new secret each time".into(),
        }
    }

    /// The error for credentials sealed in another session.
    fn sealed_unreadable(&self) -> CoreError {
        CoreError::CredentialStoreUnavailable(match self {
            Self::NoPortal(detail) => format!(
                "Flectar Mail's credentials are sealed with your desktop keyring through the Secret portal, which this session doesn't offer ({detail})"
            ),
            Self::Refused(detail) => format!(
                "Flectar Mail's credentials are sealed with your desktop keyring through the Secret portal, which gave no secret ({detail}); unlock your keyring and try again"
            ),
            Self::Changing => WALLET_CLOSED.into(),
        })
    }
}

impl PortalCredentialStore {
    /// Credentials sealed in the file at `sealed` with the secret `portal`
    /// returns, or kept in `keyring` when it returns none. `keyring_locked`
    /// tells whether the default keyring exists and is locked, without
    /// prompting the user.
    pub fn new(
        sealed: impl Into<PathBuf>,
        keyring: Arc<dyn CredentialStore>,
        grant_keyring: &'static str,
        portal: impl Fn() -> Result<PortalSecret> + Send + Sync + 'static,
        keyring_locked: impl Fn() -> Result<bool> + Send + Sync + 'static,
    ) -> Self {
        Self {
            sealed: sealed.into(),
            keyring,
            grant_keyring,
            portal: Box::new(portal),
            keyring_locked: Box::new(keyring_locked),
            chosen: Mutex::new(None),
        }
    }

    /// The store for this session. A failure, such as a keyring the user
    /// didn't unlock, isn't remembered, so the next use asks again.
    fn chosen(&self) -> Result<Arc<dyn CredentialStore>> {
        let mut chosen = self.chosen.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(store) = chosen.as_ref() {
            return Ok(store.clone());
        }
        let store: Arc<dyn CredentialStore> = match self.sealed_store()? {
            Ok(sealed) => Arc::new(MigratingCredentialStore::new(
                Arc::new(sealed),
                self.keyring.clone(),
            )),
            Err(unsealed) => {
                // The keyring doesn't have credentials sealed in another
                // session, and they can't be opened without the portal.
                if self.sealed.exists() {
                    return Err(unsealed.sealed_unreadable());
                }
                self.check_keyring(&unsealed)?;
                tracing::warn!(
                    reason = %unsealed.reason(),
                    "credential: no secret from the Secret portal; using the keyring over D-Bus"
                );
                self.keyring.clone()
            }
        };
        *chosen = Some(store.clone());
        Ok(store)
    }

    /// The sealed file with a secret that opens it again in later sessions.
    fn sealed_store(&self) -> Result<Sealed> {
        let first = match self.ask_portal()? {
            Ok(sealed) if !self.sealed.exists() => sealed,
            answer => return Ok(answer),
        };
        Ok(self.ask_portal()?.and_then(|second| {
            if second.same_secret(&first) {
                Ok(second)
            } else {
                Err(Unsealed::Changing)
            }
        }))
    }

    /// The sealed file with the secret the portal gives now.
    fn ask_portal(&self) -> Result<Sealed> {
        Ok(match (self.portal)()? {
            PortalSecret::Secret(mut secret) => {
                let sealed = SealedFileCredentialStore::new(&self.sealed, &secret)
                    .map_err(|_| Unsealed::Refused(format!("it returned {} bytes", secret.len())));
                wipe(&mut secret);
                sealed
            }
            PortalSecret::NoPortal(detail) => Err(Unsealed::NoPortal(detail)),
            PortalSecret::Refused(detail) => Err(Unsealed::Refused(detail)),
        })
    }

    /// Fails when the keyring can't be used directly.
    fn check_keyring(&self, unsealed: &Unsealed) -> Result<()> {
        match (self.keyring_locked)() {
            // Access to the keyring wouldn't open the wallet.
            Ok(true) | Err(CoreError::CredentialStoreUnavailable(_))
                if matches!(unsealed, Unsealed::Changing) =>
            {
                Err(CoreError::CredentialStoreUnavailable(WALLET_CLOSED.into()))
            }
            // The portal's backend already asked the user to unlock it.
            Ok(true) if matches!(unsealed, Unsealed::Refused(_)) => {
                Err(CoreError::CredentialStoreUnavailable(
                    "the keyring is locked; unlock it and try again".into(),
                ))
            }
            Ok(_) => Ok(()),
            Err(CoreError::CredentialStoreUnavailable(message)) => {
                Err(CoreError::CredentialStoreUnavailable(format!(
                    "{message}. {}, so Flectar Mail needs access to the keyring: run `{}` and start it again",
                    unsealed.reason(),
                    self.grant_keyring
                )))
            }
            Err(error) => Err(error),
        }
    }
}

impl CredentialStore for PortalCredentialStore {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
        self.chosen()?.store(account_id, slot, secret)
    }

    fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
        self.chosen()?.load(account_id, slot)
    }

    fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
        self.chosen()?.delete(account_id, slot)
    }

    fn delete_all(&self, account_id: i64) -> Result<()> {
        self.chosen()?.delete_all(account_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const GRANT: &str = "grant access";

    /// The keyring over D-Bus, which a sandbox may not reach.
    #[derive(Default)]
    struct Keyring {
        map: Mutex<HashMap<(i64, Slot), String>>,
        locked: AtomicBool,
        unreachable: AtomicBool,
    }

    impl Keyring {
        fn get(&self, account: i64, slot: Slot) -> Option<String> {
            self.map.lock().unwrap().get(&(account, slot)).cloned()
        }

        fn check(&self) -> Result<()> {
            if self.unreachable.load(Ordering::Relaxed) {
                return Err(CoreError::CredentialStoreUnavailable(
                    "no keyring service is running".into(),
                ));
            }
            Ok(())
        }

        fn locked(&self) -> Result<bool> {
            self.check()?;
            Ok(self.locked.load(Ordering::Relaxed))
        }
    }

    impl CredentialStore for Keyring {
        fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
            self.check()?;
            self.map
                .lock()
                .unwrap()
                .insert((account_id, slot), secret.into());
            Ok(())
        }

        fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
            self.check()?;
            self.get(account_id, slot)
                .ok_or_else(|| CoreError::Auth("no stored credential".into()))
        }

        fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
            self.check()?;
            self.map.lock().unwrap().remove(&(account_id, slot));
            Ok(())
        }

        fn delete_all(&self, account_id: i64) -> Result<()> {
            self.check()?;
            self.map
                .lock()
                .unwrap()
                .retain(|(account, _), _| *account != account_id);
            Ok(())
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Answer {
        Secret,
        /// Another secret each time.
        NewSecret,
        Empty,
        NoPortal,
        Refused,
        Fails,
    }

    /// Gives its answers in turn and then keeps giving the last one.
    #[derive(Clone)]
    struct Portal {
        answers: Arc<Mutex<VecDeque<Answer>>>,
        asked: Arc<AtomicUsize>,
    }

    impl Portal {
        fn answering(answers: &[Answer]) -> Self {
            Self {
                answers: Arc::new(Mutex::new(answers.iter().copied().collect())),
                asked: Arc::default(),
            }
        }

        fn asked(&self) -> usize {
            self.asked.load(Ordering::Relaxed)
        }

        fn retrieve(&self) -> Result<PortalSecret> {
            let asked = self.asked.fetch_add(1, Ordering::Relaxed);
            let mut answers = self.answers.lock().unwrap();
            let answer = match answers.len() {
                1 => answers[0],
                _ => answers.pop_front().unwrap(),
            };
            match answer {
                Answer::Secret => Ok(PortalSecret::Secret(vec![7; 64])),
                Answer::NewSecret => Ok(PortalSecret::Secret(vec![100 + asked as u8; 64])),
                Answer::Empty => Ok(PortalSecret::Secret(Vec::new())),
                Answer::NoPortal => Ok(PortalSecret::NoPortal("no Secret interface".into())),
                Answer::Refused => Ok(PortalSecret::Refused("it refused the request".into())),
                Answer::Fails => Err(CoreError::CredentialStoreUnavailable(
                    "the Secret portal didn't answer".into(),
                )),
            }
        }
    }

    fn sealed_in(directory: &tempfile::TempDir) -> PathBuf {
        directory.path().join("credentials.sealed")
    }

    fn portal_store(
        directory: &tempfile::TempDir,
        keyring: &Arc<Keyring>,
        portal: &Portal,
    ) -> PortalCredentialStore {
        let portal = portal.clone();
        let default_keyring = keyring.clone();
        PortalCredentialStore::new(
            sealed_in(directory),
            keyring.clone(),
            GRANT,
            move || portal.retrieve(),
            move || default_keyring.locked(),
        )
    }

    #[test]
    fn the_portals_secret_seals_credentials_and_moves_the_keyrings() {
        let directory = tempfile::tempdir().unwrap();
        let keyring = Arc::new(Keyring::default());
        keyring.store(1, Slot::Password, "old").unwrap();
        let portal = Portal::answering(&[Answer::Secret]);
        let store = portal_store(&directory, &keyring, &portal);
        store.store(2, Slot::Password, "new").unwrap();
        assert_eq!(store.load(1, Slot::Password).unwrap(), "old");
        assert_eq!(keyring.get(1, Slot::Password), None, "moved into the file");
        assert_eq!(keyring.get(2, Slot::Password), None);
        assert!(sealed_in(&directory).exists());
        assert_eq!(portal.asked(), 2, "asked twice before the file is created");

        let next_session = portal_store(&directory, &keyring, &portal);
        assert_eq!(next_session.load(2, Slot::Password).unwrap(), "new");
        assert_eq!(portal.asked(), 3, "asked once for a file that exists");
    }

    #[test]
    fn a_secret_that_changes_seals_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let keyring = Arc::new(Keyring::default());
        keyring.store(1, Slot::Password, "old").unwrap();
        let portal = Portal::answering(&[Answer::NewSecret]);
        let store = portal_store(&directory, &keyring, &portal);
        store.store(2, Slot::Password, "new").unwrap();
        assert_eq!(store.load(1, Slot::Password).unwrap(), "old");
        assert_eq!(keyring.get(1, Slot::Password).as_deref(), Some("old"));
        assert_eq!(keyring.get(2, Slot::Password).as_deref(), Some("new"));
        assert!(!sealed_in(&directory).exists());
        assert_eq!(portal.asked(), 2);

        // Once the keyring keeps the secret, the credentials move.
        let next_session =
            portal_store(&directory, &keyring, &Portal::answering(&[Answer::Secret]));
        assert_eq!(next_session.load(2, Slot::Password).unwrap(), "new");
        assert_eq!(keyring.get(2, Slot::Password), None);
        assert!(sealed_in(&directory).exists());
    }

    #[test]
    fn a_secret_that_changes_asks_for_the_wallet() {
        for (locked, unreachable) in [(true, false), (false, true)] {
            let directory = tempfile::tempdir().unwrap();
            let keyring = Arc::new(Keyring::default());
            keyring.locked.store(locked, Ordering::Relaxed);
            keyring.unreachable.store(unreachable, Ordering::Relaxed);
            let portal = Portal::answering(&[Answer::NewSecret, Answer::NewSecret, Answer::Secret]);
            let store = portal_store(&directory, &keyring, &portal);
            assert_eq!(
                store
                    .store(1, Slot::Password, "hunter2")
                    .unwrap_err()
                    .to_string(),
                "secure credential storage is unavailable: the Secret portal gave a new secret \
                 each time, as KWallet does while the wallet is closed; try again and open the \
                 wallet when asked"
            );
            assert_eq!(keyring.get(1, Slot::Password), None);
            assert!(!sealed_in(&directory).exists());

            // The next use asks again.
            store.store(1, Slot::Password, "hunter2").unwrap();
            assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
            assert!(sealed_in(&directory).exists());
            assert_eq!(portal.asked(), 4);
        }
    }

    #[test]
    fn a_new_secret_leaves_the_sealed_file_alone() {
        let directory = tempfile::tempdir().unwrap();
        let keyring = Arc::new(Keyring::default());
        portal_store(&directory, &keyring, &Portal::answering(&[Answer::Secret]))
            .store(1, Slot::Password, "sealed")
            .unwrap();
        let before = std::fs::read(sealed_in(&directory)).unwrap();

        let portal = Portal::answering(&[Answer::NewSecret]);
        let store = portal_store(&directory, &keyring, &portal);
        for error in [
            store.load(1, Slot::Password).unwrap_err(),
            store.store(2, Slot::Password, "new").unwrap_err(),
        ] {
            assert_eq!(
                error.to_string(),
                format!(
                    "secure credential storage is unavailable: {} can't be opened with the secret \
                     your desktop keyring gave. Unlock your keyring and start Flectar Mail again. \
                     If that doesn't help, delete the file and sign in to your accounts again",
                    sealed_in(&directory).display()
                )
            );
        }
        assert_eq!(portal.asked(), 1, "one prompt a session");
        assert_eq!(std::fs::read(sealed_in(&directory)).unwrap(), before);
        assert_eq!(keyring.get(2, Slot::Password), None);
    }

    #[test]
    fn without_a_secret_the_keyring_is_used_directly() {
        for answer in [Answer::NoPortal, Answer::Refused, Answer::Empty] {
            let directory = tempfile::tempdir().unwrap();
            let keyring = Arc::new(Keyring::default());
            let portal = Portal::answering(&[answer]);
            let store = portal_store(&directory, &keyring, &portal);
            store.store(1, Slot::Password, "hunter2").unwrap();
            assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
            assert_eq!(keyring.get(1, Slot::Password).as_deref(), Some("hunter2"));
            assert!(!sealed_in(&directory).exists(), "{answer:?}");
            assert_eq!(portal.asked(), 1, "{answer:?}: asked once a session");
        }
    }

    #[test]
    fn a_keyring_out_of_reach_needs_access() {
        for (answer, why) in [
            (Answer::NoPortal, "Your desktop has no Secret portal"),
            (
                Answer::Refused,
                "The Secret portal gave no secret (it refused the request)",
            ),
            (
                Answer::Empty,
                "The Secret portal gave no secret (it returned 0 bytes)",
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let keyring = Arc::new(Keyring::default());
            keyring.unreachable.store(true, Ordering::Relaxed);
            let store = portal_store(&directory, &keyring, &Portal::answering(&[answer]));
            assert_eq!(
                store.load(1, Slot::Password).unwrap_err().to_string(),
                format!(
                    "secure credential storage is unavailable: no keyring service is running. \
                     {why}, so Flectar Mail needs access to the keyring: run `{GRANT}` and start \
                     it again"
                )
            );

            // Not remembered: a keyring service that starts later is used.
            keyring.unreachable.store(false, Ordering::Relaxed);
            store.store(1, Slot::Password, "hunter2").unwrap();
            assert_eq!(keyring.get(1, Slot::Password).as_deref(), Some("hunter2"));
        }
    }

    #[test]
    fn a_refusal_while_the_keyring_is_locked_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let keyring = Arc::new(Keyring::default());
        keyring.locked.store(true, Ordering::Relaxed);
        let portal = Portal::answering(&[Answer::Refused, Answer::Secret]);
        let store = portal_store(&directory, &keyring, &portal);
        assert_eq!(
            store
                .store(1, Slot::Password, "hunter2")
                .unwrap_err()
                .to_string(),
            "secure credential storage is unavailable: the keyring is locked; unlock it and try \
             again"
        );
        assert_eq!(keyring.get(1, Slot::Password), None);
        // The next use asks the portal, and with it the user, again.
        store.store(1, Slot::Password, "hunter2").unwrap();
        assert_eq!(keyring.get(1, Slot::Password), None);
        assert!(sealed_in(&directory).exists());
        assert_eq!(portal.asked(), 3);
    }

    #[test]
    fn a_locked_keyring_is_used_when_no_portal_asked_to_unlock_it() {
        let directory = tempfile::tempdir().unwrap();
        let keyring = Arc::new(Keyring::default());
        keyring.locked.store(true, Ordering::Relaxed);
        portal_store(
            &directory,
            &keyring,
            &Portal::answering(&[Answer::NoPortal]),
        )
        .store(1, Slot::Password, "hunter2")
        .unwrap();
        assert_eq!(keyring.get(1, Slot::Password).as_deref(), Some("hunter2"));
    }

    #[test]
    fn credentials_sealed_before_never_move_to_the_keyring() {
        let directory = tempfile::tempdir().unwrap();
        let keyring = Arc::new(Keyring::default());
        portal_store(&directory, &keyring, &Portal::answering(&[Answer::Secret]))
            .store(1, Slot::Password, "sealed")
            .unwrap();
        for (answer, ending) in [
            (
                Answer::NoPortal,
                "through the Secret portal, which this session doesn't offer (no Secret \
                 interface)",
            ),
            (
                Answer::Refused,
                "through the Secret portal, which gave no secret (it refused the request); \
                 unlock your keyring and try again",
            ),
            (
                Answer::Empty,
                "through the Secret portal, which gave no secret (it returned 0 bytes); unlock \
                 your keyring and try again",
            ),
        ] {
            let portal = Portal::answering(&[answer, Answer::Secret]);
            let store = portal_store(&directory, &keyring, &portal);
            let error = store.store(2, Slot::Password, "new").unwrap_err();
            assert!(error.to_string().ends_with(ending), "{error}");
            assert_eq!(keyring.get(2, Slot::Password), None);
            // Not remembered: the next use asks again.
            assert_eq!(store.load(1, Slot::Password).unwrap(), "sealed");
            assert_eq!(portal.asked(), 2);
        }
    }

    #[test]
    fn a_failed_request_is_made_again_on_the_next_use() {
        let directory = tempfile::tempdir().unwrap();
        let keyring = Arc::new(Keyring::default());
        let portal = Portal::answering(&[Answer::Fails, Answer::Secret]);
        let store = portal_store(&directory, &keyring, &portal);
        assert_eq!(
            store.load(1, Slot::Password).unwrap_err().to_string(),
            "secure credential storage is unavailable: the Secret portal didn't answer"
        );
        store.store(1, Slot::Password, "hunter2").unwrap();
        assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
        assert_eq!(keyring.get(1, Slot::Password), None);
        assert_eq!(portal.asked(), 3);
    }
}
