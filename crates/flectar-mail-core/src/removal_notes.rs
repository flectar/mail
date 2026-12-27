//! What an account's removal has left to do. The note of a removal
//! (`cross_store_operations`) is made before anything goes, and with it what
//! the keyring holds of the account, in `app_settings`: a keyring can't list
//! its entries, and what names them goes with the account. Both stay until
//! nothing of the account is left, also over [`Core::delete_all_local_data`].

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::Core;
use crate::accounts::credentials::{self, Slot};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::links::LinkServiceKind;
use crate::models::{CalendarConnectionKind, MailProtocol, now_ms};

/// The keys in `app_settings` of what the keyring holds of the accounts
/// being removed: this, and the account's number.
pub(crate) const IN_KEYRING: &str = "accounts.removed:";

/// The number of the app's own secrets, which no account has. Only the
/// passwords of services for large files and the addresses of calendar
/// subscriptions are noted under it.
pub(crate) const APP: i64 = 0;

/// What the keyring holds of an account being removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InKeyring {
    /// Its own sign-ins. Local mail has none.
    sign_ins: bool,
    /// The calendar connections with a password.
    calendar_connections: BTreeSet<i64>,
    /// The services for large files with a password. They belong to no
    /// account, so only [`APP`] has some.
    #[serde(default)]
    link_services: BTreeSet<i64>,
    /// The calendar subscriptions, by their `address_key`. They belong to no
    /// account either.
    #[serde(default)]
    calendar_subscriptions: BTreeSet<i64>,
}

impl InKeyring {
    const NOTHING: Self = Self {
        sign_ins: false,
        calendar_connections: BTreeSet::new(),
        link_services: BTreeSet::new(),
        calendar_subscriptions: BTreeSet::new(),
    };

    /// What to look for where nothing says what the keyring holds.
    const UNKNOWN: Self = Self {
        sign_ins: true,
        calendar_connections: BTreeSet::new(),
        link_services: BTreeSet::new(),
        calendar_subscriptions: BTreeSet::new(),
    };

    fn key(account_id: i64) -> String {
        format!("{IN_KEYRING}{account_id}")
    }

    /// What was noted of the account. `None` for a removal noted by an
    /// earlier version of the app, or whose entry doesn't read.
    fn noted(conn: &Connection, account_id: i64) -> Result<Option<Self>> {
        let value: Option<String> = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                [Self::key(account_id)],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.and_then(|value| serde_json::from_str(&value).ok()))
    }

    /// What is left of it once `deleted` is gone.
    fn without(mut self, deleted: &Self) -> Self {
        self.sign_ins &= !deleted.sign_ins;
        self.calendar_connections
            .retain(|id| !deleted.calendar_connections.contains(id));
        self.link_services
            .retain(|id| !deleted.link_services.contains(id));
        self.calendar_subscriptions
            .retain(|id| !deleted.calendar_subscriptions.contains(id));
        self
    }

    fn note(&self, conn: &Connection, account_id: i64) -> Result<()> {
        conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![Self::key(account_id), serde_json::to_string(self)?],
        )?;
        Ok(())
    }
}

/// Note that the account is being removed, and what the keyring holds of it:
/// its sign-ins, and the passwords of `calendar_connections`.
fn note(conn: &Connection, account_id: i64, calendar_connections: BTreeSet<i64>) -> Result<()> {
    conn.execute(
        "INSERT INTO cross_store_operations (kind, account_id, created_at)
         VALUES ('remove_account', ?1, ?2)
         ON CONFLICT(kind, account_id) DO NOTHING",
        params![account_id, now_ms()],
    )?;
    let protocol = repo::accounts::protocol(conn, account_id)?;
    let mut held = match InKeyring::noted(conn, account_id)? {
        Some(noted) => noted,
        None if protocol == Some(MailProtocol::Local) => InKeyring::NOTHING,
        None => InKeyring::UNKNOWN,
    };
    // What was noted may be of an earlier account with the number.
    held.sign_ins |= protocol.is_some_and(|protocol| protocol != MailProtocol::Local);
    held.calendar_connections.extend(calendar_connections);
    held.note(conn, account_id)
}

/// Note the passwords of `calendar_connections`, which nothing else names
/// any more, for a number that no account has. None gets it from now on, and
/// what else the keyring holds under it goes too.
fn note_passwords(
    conn: &Connection,
    account_id: i64,
    calendar_connections: BTreeSet<i64>,
) -> Result<()> {
    if calendar_connections.is_empty() {
        return Ok(());
    }
    let mut held = InKeyring::noted(conn, account_id)?.unwrap_or(InKeyring::UNKNOWN);
    held.calendar_connections.extend(calendar_connections);
    held.note(conn, account_id)?;
    repo::accounts::numbers_taken_up_to(conn, account_id)
}

/// Note the password of the service for large files with this id, or of all
/// of them, before it goes from the store. The app's own keys stay: a launch
/// could otherwise delete one that was entered since. Returns whether there
/// was one: an account's storage has no password of its own.
pub(crate) fn note_link_services(conn: &Connection, id: Option<i64>) -> Result<bool> {
    let services: BTreeSet<i64> = conn
        .prepare("SELECT id FROM link_services WHERE kind = ?1 AND id = COALESCE(?2, id)")?
        .query_map(params![LinkServiceKind::Nextcloud.as_str(), id], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<_>>()?;
    if services.is_empty() {
        return Ok(false);
    }
    let mut held = InKeyring::noted(conn, APP)?.unwrap_or(InKeyring::NOTHING);
    held.link_services.extend(services);
    held.note(conn, APP)?;
    Ok(true)
}

/// Note the addresses of these calendar subscriptions before they go from
/// the calendar store.
pub(crate) fn note_calendar_subscriptions(
    conn: &Connection,
    subscriptions: BTreeSet<i64>,
) -> Result<()> {
    if subscriptions.is_empty() {
        return Ok(());
    }
    let mut held = InKeyring::noted(conn, APP)?.unwrap_or(InKeyring::NOTHING);
    held.calendar_subscriptions.extend(subscriptions);
    held.note(conn, APP)
}

/// What to delete from the keyring under the number. A service for large
/// files that is there has the number of one that is gone, and keeps its
/// password: that is taken out of the note. So do the calendar subscriptions
/// that are there, `subscribed`.
fn to_delete(conn: &Connection, account_id: i64, subscribed: &BTreeSet<i64>) -> Result<InKeyring> {
    let noted = InKeyring::noted(conn, account_id)?;
    if account_id != APP {
        return Ok(noted.unwrap_or(InKeyring::UNKNOWN));
    }
    let mut held = noted.unwrap_or(InKeyring::NOTHING);
    held.sign_ins = false;
    let there: BTreeSet<i64> = conn
        .prepare("SELECT id FROM link_services WHERE kind = ?1")?
        .query_map([LinkServiceKind::Nextcloud.as_str()], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    held.link_services.retain(|id| !there.contains(id));
    held.calendar_subscriptions
        .retain(|id| !subscribed.contains(id));
    held.note(conn, account_id)?;
    Ok(held)
}

/// Note that the keyring may hold the sign-ins of an account that a start
/// over could not read. The files under its number that didn't read stay, so
/// this is no note of a removal.
pub(crate) fn note_lost(conn: &Connection, account_id: i64) -> Result<()> {
    let mut held = InKeyring::noted(conn, account_id)?.unwrap_or(InKeyring::UNKNOWN);
    held.sign_ins = true;
    held.note(conn, account_id)
}

/// Whether something may be left of the number, and no account has it.
fn is_left(conn: &Connection, account_id: i64) -> Result<bool> {
    let noted = is_noted(conn, account_id)?
        || conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM app_settings WHERE key = ?1)",
            [InKeyring::key(account_id)],
            |row| row.get(0),
        )?;
    Ok(noted && repo::accounts::protocol(conn, account_id)?.is_none())
}

fn is_noted(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM cross_store_operations
                        WHERE kind = 'remove_account' AND account_id = ?1)",
        [account_id],
        |row| row.get(0),
    )?)
}

/// The numbers without an account that something is still left of, in the
/// keyring or beside the stores. An account that is still there keeps its
/// sign-ins: the calendar or the files store stopped its removal, and a
/// launch that can read them goes on with it.
fn unfinished(conn: &Connection) -> Result<Vec<i64>> {
    let mut numbers = noted(conn)?;
    let settings: Vec<String> = conn
        .prepare(
            "SELECT substr(key, length(?1) + 1) FROM app_settings
             WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
        )?
        .query_map([IN_KEYRING], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for number in settings.iter().filter_map(|number| number.parse().ok()) {
        if !numbers.contains(&number) {
            numbers.push(number);
        }
    }
    let mut unfinished = Vec::new();
    for number in numbers {
        if repo::accounts::protocol(conn, number)?.is_none() {
            unfinished.push(number);
        }
    }
    Ok(unfinished)
}

/// The accounts noted as being removed, the first noted first.
pub(crate) fn noted(conn: &Connection) -> Result<Vec<i64>> {
    Ok(conn
        .prepare(
            "SELECT account_id FROM cross_store_operations
             WHERE kind = 'remove_account' ORDER BY created_at, account_id",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Nothing is left of the account, unless more was noted meanwhile.
fn forget(conn: &mut Connection, account_id: i64) -> Result<()> {
    let tx = conn.transaction()?;
    if InKeyring::noted(&tx, account_id)?.is_some_and(|held| held != InKeyring::NOTHING) {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM cross_store_operations
         WHERE kind = 'remove_account' AND account_id = ?1",
        [account_id],
    )?;
    tx.execute(
        "DELETE FROM app_settings WHERE key = ?1",
        [InKeyring::key(account_id)],
    )?;
    tx.commit()?;
    Ok(())
}

/// Delete every setting but the numbers that accounts had, and what the
/// keyring still holds of accounts being removed.
pub(crate) fn empty_settings(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM app_settings WHERE key <> ?1 AND substr(key, 1, length(?2)) <> ?2",
        [repo::accounts::NUMBERS_TAKEN, IN_KEYRING],
    )?;
    Ok(())
}

/// The calendar subscriptions of this device, by their `address_key`.
pub(crate) fn calendar_subscriptions(conn: &Connection) -> Result<BTreeSet<i64>> {
    Ok(conn
        .prepare("SELECT address_key FROM calendar_subscriptions")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The calendar connections of the account that have a password of their own.
fn with_password(conn: &Connection, account_id: i64) -> Result<BTreeSet<i64>> {
    Ok(repo::caldav::account_connections(conn, account_id)?
        .into_iter()
        .filter(|connection| connection.kind == CalendarConnectionKind::Generic)
        .map(|connection| connection.id)
        .collect())
}

impl Core {
    /// Note that the accounts are being removed, all of them at once, and
    /// what the keyring holds of each.
    pub(crate) async fn note_removals(&self, account_ids: Vec<i64>) -> Result<()> {
        let passwords = self
            .calendar_db
            .read(move |conn| {
                let mut passwords = BTreeMap::new();
                for account_id in account_ids {
                    passwords.insert(account_id, with_password(conn, account_id)?);
                }
                Ok(passwords)
            })
            .await?;
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                for (account_id, connections) in passwords {
                    note(&tx, account_id, connections)?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Note the passwords of the calendars that a number no account has left
    /// in the calendar store, before they go from there.
    pub(crate) async fn note_calendar_passwords(&self, account_id: i64) -> Result<()> {
        let connections = self
            .calendar_db
            .read(move |conn| with_password(conn, account_id))
            .await?;
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                note_passwords(&tx, account_id, connections)?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Delete what is left of an account that is gone from the stores: its
    /// files, and what the keyring holds of it. The note stays while
    /// something is left, and the next launch tries again.
    pub(crate) async fn finish_removal(&self, account_id: i64) -> Result<()> {
        let _cleanup = self.removal_cleanup_lock.lock().await;
        // Another clean-up may have been here meanwhile, and a new account
        // may have the number since.
        if !self.db.read(move |conn| is_left(conn, account_id)).await? {
            return Ok(());
        }
        // Only passwords are noted of a number that a start over left files
        // of: those that didn't read stay.
        let removed = self.db.read(move |conn| is_noted(conn, account_id)).await?;
        let files = match removed {
            true => self.remove_account_files(account_id).await,
            false => Ok(()),
        };
        let keyring = self.forget_in_keyring(account_id).await;
        if files.is_ok() && keyring.is_ok() {
            self.db.write(move |conn| forget(conn, account_id)).await?;
        }
        files.and(keyring)
    }

    /// [`Self::finish_removal`] at the start of a launch, which leaves the
    /// keyring for later: it may ask the user, who has no window yet.
    pub(crate) async fn finish_removal_without_keyring(&self, account_id: i64) -> Result<()> {
        if let Err(error) = self.remove_account_files(account_id).await {
            tracing::warn!(account_id, %error, "files of a removed account stay for now");
            return Ok(());
        }
        self.db
            .write(move |conn| {
                if InKeyring::noted(conn, account_id)? == Some(InKeyring::NOTHING) {
                    forget(conn, account_id)?;
                }
                Ok(())
            })
            .await
    }

    /// [`Self::finish_removal`] of every account that is gone from the
    /// stores. Returns why something is still left, if so.
    pub(crate) async fn finish_removals(&self) -> Result<Option<CoreError>> {
        let unfinished = self.db.read(|conn| unfinished(conn)).await?;
        let mut left = None;
        for account_id in unfinished {
            if let Err(error) = self.finish_removal(account_id).await {
                tracing::warn!(account_id, %error, "something of a removed account stays for now");
                left = left.or(Some(error));
            }
        }
        Ok(left)
    }

    /// Delete what the keyring holds of a removed account, and note that it
    /// holds nothing any more, so that it isn't asked again.
    async fn forget_in_keyring(&self, account_id: i64) -> Result<()> {
        let subscribed = if account_id == APP {
            self.calendar_db
                .read(|conn| calendar_subscriptions(conn))
                .await?
        } else {
            BTreeSet::new()
        };
        let held = self
            .db
            .write(move |conn| to_delete(conn, account_id, &subscribed))
            .await?;
        if held == InKeyring::NOTHING {
            return Ok(());
        }
        let calendars = held.calendar_connections.iter().copied();
        let services = held.link_services.iter().copied();
        let subscriptions = held.calendar_subscriptions.iter().copied();
        let slots: Vec<Slot> = calendars
            .map(Slot::CaldavPassword)
            .chain(services.map(Slot::LinkServicePassword))
            .chain(subscriptions.map(Slot::CalendarSubscription))
            .collect();
        for slot in slots {
            credentials::delete_async(self.credentials.clone(), account_id, slot).await?;
        }
        if held.sign_ins {
            credentials::delete_all_async(self.credentials.clone(), account_id).await?;
        }
        self.db
            .write(move |conn| {
                InKeyring::noted(conn, account_id)?
                    .map_or(InKeyring::NOTHING, |noted| noted.without(&held))
                    .note(conn, account_id)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::accounts::credentials::{CredentialStore, DevelopmentFileCredentialStore};
    use crate::config::Paths;
    use crate::db::testutil;
    use crate::start_over;

    /// A keyring that can be locked, and how often it was asked to delete.
    struct Keyring {
        inner: DevelopmentFileCredentialStore,
        locked: AtomicBool,
        asked: AtomicUsize,
    }

    impl Keyring {
        fn new(directory: &Path) -> Arc<Self> {
            Arc::new(Self {
                inner: DevelopmentFileCredentialStore::new(directory.join("credentials.json")),
                locked: AtomicBool::new(false),
                asked: AtomicUsize::new(0),
            })
        }

        fn lock(&self, locked: bool) {
            self.locked.store(locked, Ordering::SeqCst);
        }

        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }

        fn answer(&self) -> Result<()> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            match self.locked.load(Ordering::SeqCst) {
                true => Err(CoreError::CredentialStoreUnavailable("locked".into())),
                false => Ok(()),
            }
        }

        /// Whether it has the secret, locked or not.
        fn has(&self, account_id: i64, slot: Slot) -> bool {
            self.inner.load(account_id, slot).is_ok()
        }
    }

    impl CredentialStore for Keyring {
        fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
            self.inner.store(account_id, slot, secret)
        }

        fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
            self.inner.load(account_id, slot)
        }

        fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
            self.answer()?;
            self.inner.delete(account_id, slot)
        }

        // As the system's keyring, which can't list what it holds.
        fn delete_all(&self, account_id: i64) -> Result<()> {
            self.answer()?;
            self.inner.delete(account_id, Slot::Password)
        }
    }

    /// A launch. No window reports in, so nothing after it runs by itself.
    async fn start(paths: &Paths, keyring: &Arc<Keyring>) -> Core {
        Core::start_mail_ui_with_credentials(paths.clone(), keyring.clone())
            .await
            .unwrap()
    }

    /// Account 1, which has a password, a calendar with another one, and a
    /// message's file.
    async fn seed(core: &Core, paths: &Paths, keyring: &Keyring) {
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        core.calendar_db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                     VALUES (7, 1, 'generic', 'https://cal/')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for slot in [Slot::Password, Slot::CaldavPassword(7)] {
            keyring.store(1, slot, "secret").unwrap();
        }
        std::fs::create_dir_all(paths.mail_dir(1)).unwrap();
        std::fs::write(paths.mail_dir(1).join("1-1.eml"), b"a message").unwrap();
    }

    async fn accounts(core: &Core) -> usize {
        core.list_accounts().await.unwrap().len()
    }

    /// The accounts noted as being removed, and the settings of them.
    async fn waiting(core: &Core) -> (Vec<i64>, Vec<String>) {
        core.db
            .read(|conn| {
                let settings = conn
                    .prepare(
                        "SELECT key FROM app_settings WHERE key LIKE 'accounts.%' ORDER BY key",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((noted(conn)?, settings))
            })
            .await
            .unwrap()
    }

    fn nothing() -> (Vec<i64>, Vec<String>) {
        (Vec::new(), Vec::new())
    }

    #[tokio::test]
    async fn a_locked_keyring_stops_neither_a_removal_nor_a_launch() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        keyring.lock(true);

        let error = core.remove_account(1).await.unwrap_err();
        assert!(matches!(error, CoreError::CredentialStoreUnavailable(_)));
        assert_eq!(accounts(&core).await, 0, "the account is gone");
        assert!(!paths.mail_dir(1).exists());
        let left = (vec![1], vec!["accounts.removed:1".to_owned()]);
        assert_eq!(waiting(&core).await, left);
        drop(core);

        let asked = keyring.asked();
        let core = start(&paths, &keyring).await;
        assert_eq!(
            keyring.asked(),
            asked,
            "a launch asks once its window is up"
        );
        assert!(core.finish_removals().await.unwrap().is_some());
        assert_eq!(waiting(&core).await, left);
        drop(core);

        keyring.lock(false);
        let core = start(&paths, &keyring).await;
        assert!(keyring.has(1, Slot::Password));
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(!keyring.has(1, Slot::Password));
        assert!(!keyring.has(1, Slot::CaldavPassword(7)));
        assert_eq!(waiting(&core).await, nothing());
    }

    /// The part of a launch that waits for the window.
    #[tokio::test]
    async fn the_keyring_is_asked_once_the_window_is_up() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        keyring.lock(true);
        core.remove_account(1).await.unwrap_err();
        drop(core);

        keyring.lock(false);
        let core = start(&paths, &keyring).await;
        core.notify_ui_ready();
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            while waiting(&core).await != nothing() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the launch ends the removal");
        assert!(!keyring.has(1, Slot::Password));
    }

    #[tokio::test]
    async fn local_mail_goes_without_the_keyring() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        let account_id = core.ensure_local_mail().await.unwrap();
        keyring.lock(true);
        core.remove_account(account_id).await.unwrap();
        assert_eq!(core.local_mail_account().await.unwrap(), None);
        assert_eq!(keyring.asked(), 0);
        assert_eq!(waiting(&core).await, nothing());
    }

    #[tokio::test]
    async fn a_file_that_stays_stops_neither_a_removal_nor_a_launch() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        // A file in the place of a folder can't be removed as one.
        let stuck = paths.attachments_dir(1);
        std::fs::create_dir_all(stuck.parent().unwrap()).unwrap();
        std::fs::write(&stuck, b"not a folder").unwrap();

        let error = core.remove_account(1).await.unwrap_err();
        assert!(matches!(error, CoreError::Io(_)), "{error}");
        assert_eq!(accounts(&core).await, 0);
        assert!(
            !keyring.has(1, Slot::Password),
            "the sign-in goes all the same"
        );
        assert_eq!(waiting(&core).await.0, [1]);
        drop(core);

        let asked = keyring.asked();
        let core = start(&paths, &keyring).await;
        assert!(core.finish_removals().await.unwrap().is_some());
        assert_eq!(waiting(&core).await.0, [1]);
        drop(core);

        std::fs::remove_file(&stuck).unwrap();
        let core = start(&paths, &keyring).await;
        assert_eq!(waiting(&core).await, nothing());
        assert_eq!(keyring.asked(), asked, "it holds nothing any more");
    }

    /// What somebody is left with whose keyring stopped an earlier version
    /// of the app: a note alone, and all else still there.
    #[tokio::test]
    async fn a_note_of_an_earlier_version_leaves_nothing_in_the_keyring() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO cross_store_operations (kind, account_id, created_at)
                     VALUES ('remove_account', 1, 1000)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(core);

        keyring.lock(true);
        let core = start(&paths, &keyring).await;
        assert_eq!(accounts(&core).await, 0);
        assert!(core.finish_removals().await.unwrap().is_some());
        keyring.lock(false);
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(!keyring.has(1, Slot::Password));
        assert!(!keyring.has(1, Slot::CaldavPassword(7)));
        assert_eq!(waiting(&core).await, nothing());
    }

    /// A calendar whose account is gone goes at a launch. Its password goes
    /// too, once the keyring answers, and files of that number stay.
    #[tokio::test]
    async fn the_password_of_a_calendar_without_an_account_goes_too() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        core.db
            .write(|conn| repo::accounts::delete(conn, 1))
            .await
            .unwrap();
        drop(core);

        keyring.lock(true);
        let asked = keyring.asked();
        let core = start(&paths, &keyring).await;
        assert_eq!(keyring.asked(), asked);
        assert!(core.finish_removals().await.unwrap().is_some());
        assert_eq!(
            waiting(&core).await.1,
            ["accounts.numbers_taken", "accounts.removed:1"]
        );
        drop(core);

        keyring.lock(false);
        let core = start(&paths, &keyring).await;
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(!keyring.has(1, Slot::CaldavPassword(7)));
        assert_eq!(waiting(&core).await.1, ["accounts.numbers_taken"]);
        assert!(paths.mail_dir(1).exists());
    }

    /// The files store stops the removal at the first of them.
    #[tokio::test]
    async fn an_account_is_noted_with_all_its_shared_mailboxes() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        paths.ensure().unwrap();
        std::fs::write(paths.files_db_file(), [0xA5; 2 * 4096]).unwrap();
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        core.db
            .write(|conn| {
                conn.execute_batch(
                    "UPDATE accounts SET email = 'owner@test.dev', provider = 'microsoft',
                                         auth_kind = 'oauth2';
                     INSERT INTO accounts
                         (id, email, provider, auth_kind, username, incoming_host, incoming_port,
                          smtp_host, smtp_port, created_at, mail_protocol, settings_json)
                     SELECT 2, 'team@test.dev', provider, auth_kind, 'team', incoming_host,
                            incoming_port, smtp_host, smtp_port, 0, mail_protocol, settings_json
                     FROM accounts;",
                )?;
                testutil::share_account(conn, 2);
                Ok(())
            })
            .await
            .unwrap();

        core.remove_account(1).await.unwrap_err();
        assert_eq!(waiting(&core).await.0, [1, 2]);
        // Both are still there, and keep their sign-ins.
        assert_eq!(accounts(&core).await, 2);
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(keyring.has(1, Slot::Password));
        assert_eq!(waiting(&core).await.0, [1, 2]);
        drop(core);

        std::fs::remove_file(paths.files_db_file()).unwrap();
        let core = start(&paths, &keyring).await;
        assert_eq!(accounts(&core).await, 0);
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(!keyring.has(1, Slot::Password));
        assert_eq!(waiting(&core).await, nothing());
    }

    /// A clean-up that comes to a number after another one was done with it.
    #[tokio::test]
    async fn an_account_that_is_there_keeps_its_sign_ins() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;

        core.finish_removal(1).await.unwrap();
        assert!(keyring.has(1, Slot::Password));

        // Also while something is noted of an earlier account.
        core.db
            .write(|conn| InKeyring::UNKNOWN.note(conn, 1))
            .await
            .unwrap();
        core.finish_removal(1).await.unwrap();
        assert!(keyring.has(1, Slot::Password));
        assert!(paths.mail_dir(1).exists());
        assert_eq!(keyring.asked(), 0);
    }

    #[tokio::test]
    async fn what_was_noted_of_an_earlier_account_hides_no_sign_in() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        core.db
            .write(|conn| InKeyring::NOTHING.note(conn, 1))
            .await
            .unwrap();
        core.remove_account(1).await.unwrap();
        assert!(!keyring.has(1, Slot::Password));
        assert_eq!(waiting(&core).await, nothing());
    }

    /// The launch after a start over that could not read an account.
    #[tokio::test]
    async fn a_lost_account_leaves_the_keyring_once_the_window_is_up() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        keyring.store(9, Slot::Password, "secret").unwrap();
        let unread = paths.mail_dir(9).join("4.outgoing.eml.unreadable");
        std::fs::create_dir_all(paths.mail_dir(9)).unwrap();
        std::fs::write(&unread, b"a message").unwrap();
        core.db
            .write(|conn| {
                start_over::Aftermath {
                    lost_accounts: vec![9],
                    ..Default::default()
                }
                .leave(conn)
            })
            .await
            .unwrap();
        drop(core);

        keyring.lock(true);
        let core = start(&paths, &keyring).await;
        assert_eq!(keyring.asked(), 0, "a launch asks once its window is up");
        let left = core
            .db
            .read(|conn| start_over::Aftermath::left(conn))
            .await
            .unwrap();
        assert_eq!(left, None);
        assert!(core.finish_removals().await.unwrap().is_some());
        drop(core);

        keyring.lock(false);
        let core = start(&paths, &keyring).await;
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(!keyring.has(9, Slot::Password));
        assert_eq!(waiting(&core).await, nothing());
        assert!(unread.exists());
    }

    #[tokio::test]
    async fn delete_all_local_data_goes_on_after_a_folder_that_stays() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        // A file in the place of the account's folder, which can't be
        // removed as one. The other folder has the same number.
        std::fs::remove_dir_all(paths.mail_dir(1)).unwrap();
        std::fs::write(paths.mail_dir(1), b"not a folder").unwrap();
        std::fs::create_dir_all(paths.mail_dir(1).with_file_name("01")).unwrap();
        std::fs::create_dir_all(paths.mail_dir(9)).unwrap();

        let left = core.delete_all_local_data().await.unwrap();
        assert!(matches!(left, Some(CoreError::Io(_))));
        assert_eq!(accounts(&core).await, 0);
        assert!(!paths.mail_dir(9).exists());
        assert!(!keyring.has(1, Slot::Password));
        assert!(!keyring.has(1, Slot::CaldavPassword(7)));
        assert_eq!(waiting(&core).await.0, [1]);
    }

    /// Service 3 for large files, which has a password.
    async fn seed_service(core: &Core, keyring: &Keyring) {
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO link_services
                         (id, kind, server_url, login_name, display_name, created_at)
                     VALUES (3, 'nextcloud', 'https://files.test/', 'ana', 'Files', 0)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        keyring
            .store(APP, Slot::LinkServicePassword(3), "secret")
            .unwrap();
    }

    /// What the test's keyring deletes with the app's own secrets stands for
    /// a key that was entered since.
    #[tokio::test]
    async fn the_password_of_a_service_goes_after_delete_all_local_data() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed_service(&core, &keyring).await;
        keyring.lock(true);
        assert!(core.delete_all_local_data().await.unwrap().is_some());
        assert_eq!(waiting(&core).await.1, ["accounts.removed:0"]);
        drop(core);

        keyring.lock(false);
        keyring.store(APP, Slot::Password, "a new key").unwrap();
        let core = start(&paths, &keyring).await;
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(!keyring.has(APP, Slot::LinkServicePassword(3)));
        assert!(keyring.has(APP, Slot::Password));
        assert_eq!(waiting(&core).await, nothing());
    }

    #[tokio::test]
    async fn a_service_with_the_number_of_one_that_is_gone_keeps_its_password() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed_service(&core, &keyring).await;
        keyring.lock(true);
        assert!(core.delete_all_local_data().await.unwrap().is_some());
        keyring.lock(false);
        seed_service(&core, &keyring).await;
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(keyring.has(APP, Slot::LinkServicePassword(3)));
        assert_eq!(waiting(&core).await, nothing());
    }

    #[tokio::test]
    async fn a_removed_service_leaves_the_keyring_once_it_is_open() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed_service(&core, &keyring).await;
        keyring.lock(true);
        core.remove_link_service(3).await.unwrap_err();
        assert!(core.link_services().await.unwrap().is_empty());
        drop(core);

        keyring.lock(false);
        let core = start(&paths, &keyring).await;
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(!keyring.has(APP, Slot::LinkServicePassword(3)));
        assert_eq!(waiting(&core).await, nothing());
    }

    /// An entry of the app's own that doesn't read, or asks for more.
    #[tokio::test]
    async fn no_note_deletes_the_apps_own_keys() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        keyring.store(APP, Slot::Password, "a key").unwrap();
        for value in [
            "broken",
            r#"{"signIns":true,"calendarConnections":[],"linkServices":[3]}"#,
        ] {
            core.db
                .write(move |conn| {
                    conn.execute(
                        "INSERT INTO app_settings (key, value) VALUES ('accounts.removed:0', ?1)",
                        [value],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            assert!(core.finish_removals().await.unwrap().is_none());
            assert!(keyring.has(APP, Slot::Password), "{value}");
            assert_eq!(waiting(&core).await, nothing(), "{value}");
        }
    }

    /// Nothing says that all is deleted while the keyring holds something,
    /// also of an account that a start over could not read.
    #[tokio::test]
    async fn delete_all_local_data_tells_of_a_locked_keyring() {
        let directory = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(directory.path());
        let keyring = Keyring::new(directory.path());
        let core = start(&paths, &keyring).await;
        seed(&core, &paths, &keyring).await;
        keyring.store(9, Slot::Password, "secret").unwrap();
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO app_settings (key, value) VALUES ('files:1', '1')",
                    [],
                )?;
                start_over::Aftermath {
                    lost_accounts: vec![9],
                    ..Default::default()
                }
                .leave(conn)
            })
            .await
            .unwrap();
        keyring.lock(true);

        let left = core.delete_all_local_data().await.unwrap();
        assert!(matches!(
            left,
            Some(CoreError::CredentialStoreUnavailable(_))
        ));
        assert_eq!(accounts(&core).await, 0);
        let settings = core
            .db
            .read(|conn| {
                Ok(conn
                    .prepare("SELECT key FROM app_settings ORDER BY key")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await
            .unwrap();
        assert_eq!(settings, ["accounts.removed:1", "accounts.removed:9"]);
        drop(core);

        keyring.lock(false);
        let core = start(&paths, &keyring).await;
        assert!(core.finish_removals().await.unwrap().is_none());
        assert!(!keyring.has(1, Slot::Password));
        assert!(!keyring.has(1, Slot::CaldavPassword(7)));
        assert!(!keyring.has(9, Slot::Password));
        assert_eq!(waiting(&core).await, nothing());
        assert!(core.delete_all_local_data().await.unwrap().is_none());
    }
}
