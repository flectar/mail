//! The freedesktop Secret Service behind keyring. keyring stores items in
//! the collection behind the `default` alias, and a session without one, such
//! as a compositor started without the PAM keyring module, makes every store
//! fail. libsecret and oo7 create the collection on first use instead, and the
//! provider asks the user to choose its password; this does the same.
//!
//! keyring also expects a search to find the items of a locked collection, as
//! it does with GNOME Keyring and KWallet. KeePassXC and oo7 can't look into
//! one and find nothing, so a saved password would count as missing.
//! [`reveal`] has the user unlock it before anything is looked for.

use crate::accounts::credentials::prompts::SOONEST_ANSWER;
use crate::error::CoreError;
use dbus::blocking::Connection;
use dbus_secret_service::{Collection, EncryptionType, Error, Item, Path, SecretService};
use keyring::secret_service::decode_error;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const PROVIDER: &str = "org.freedesktop.secrets";

/// How the provider refuses what it can't do or tell while something is locked.
const IS_LOCKED: &str = "org.freedesktop.Secret.Error.IsLocked";

/// How the bus reports that the provider didn't answer in time, as while it's
/// still starting.
const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";

/// What libsecret names the collection it creates for the alias.
const DEFAULT_COLLECTION_LABEL: &str = "Default keyring";

const NO_PROVIDER: &str = "no keyring service is running; install or start one that provides \
                           the Secret Service, such as GNOME Keyring, KWallet or KeePassXC, and \
                           try again";
const FAILED_TO_START: &str = "the keyring service failed to start";
const LOCKED: &str = "the keyring is locked; unlock it and try again";
const DISMISSED: &str = "the keyring prompt was dismissed or could not be shown; try again and \
                         unlock or create the keyring when asked";

/// Whether keyring failed because the session has no default collection. It
/// reports the Secret Service's empty alias as a storage access failure.
pub(super) fn missing_default_collection(error: &keyring::Error) -> bool {
    matches!(
        error,
        keyring::Error::NoStorageAccess(cause)
            if matches!(cause.downcast_ref(), Some(Error::NoResult))
    )
}

/// Create the collection behind the `default` alias. The provider prompts for
/// the new keyring's password, and dismissing that prompt fails with a storage
/// access error carrying [`Error::Prompt`].
pub(super) fn create_default_collection() -> keyring::Result<()> {
    let service = SecretService::connect(EncryptionType::Plain)
        .map_err(|error| keyring::Error::PlatformFailure(Box::new(error)))?;
    match service.get_default_collection() {
        Ok(_) => Ok(()),
        Err(Error::NoResult) => service
            .create_collection(DEFAULT_COLLECTION_LABEL, "default")
            .map(drop)
            .map_err(decode_error),
        Err(error) => Err(decode_error(error)),
    }
}

/// Whether the collection behind the `default` alias exists and is locked.
/// Neither creates nor unlocks it, so no prompt appears.
pub(super) fn default_collection_locked() -> keyring::Result<bool> {
    let service = SecretService::connect(EncryptionType::Plain).map_err(decode_error)?;
    let locked = match service.get_default_collection() {
        Ok(collection) => collection.is_locked(),
        Err(Error::NoResult) => Ok(false),
        Err(error) => Err(error),
    };
    locked.map_err(decode_error)
}

/// What the user has to unlock before the provider can look for an item.
enum Hidden<'a> {
    /// This keyring. oo7 lists the items of a locked one, but not the
    /// attributes that a search goes by.
    Keyring(Collection<'a>),
    /// One of KeePassXC's databases, or it has none open. It tells nothing but
    /// the name of a locked one, not even whether other apps may use it.
    Database,
}

/// Where the provider may hide the item of `user` under `service`, without
/// showing a prompt. `None` if it can say itself whether it has the item.
fn hidden<'a>(
    provider: &'a SecretService,
    service: &str,
    user: &str,
) -> keyring::Result<Option<Hidden<'a>>> {
    match hiding_place(provider, service, user) {
        // A provider without all these properties is neither of the two. One
        // that didn't answer in time may be.
        Err(error) if !is(&error, NO_REPLY) => Ok(None),
        place => place.map_err(decode_error),
    }
}

fn hiding_place<'a>(
    provider: &'a SecretService,
    service: &str,
    user: &str,
) -> Result<Option<Hidden<'a>>, Error> {
    let default = match provider.get_default_collection() {
        Err(Error::NoResult) => None,
        keyring => Some(keyring?),
    };
    if let Some(keyring) = default {
        if !keyring.is_locked()? {
            return Ok(None);
        }
        let first = {
            let items = keyring.get_all_items()?;
            items.first().map(Item::get_attributes)
        };
        if let Some(attributes) = first {
            if !refused(attributes)? {
                return Ok(None);
            }
            // Another keyring that's open may have it.
            let found = provider.search_items(attributes_of(service, user))?;
            let nowhere = found.unlocked.is_empty() && found.locked.is_empty();
            return Ok(nowhere.then_some(Hidden::Keyring(keyring)));
        }
    }
    // Like KeePassXC, this is content with one open database.
    for collection in provider.get_all_collections()? {
        if !collection.is_locked()? || !refused(created(&collection))? {
            return Ok(None);
        }
    }
    Ok(Some(Hidden::Database))
}

/// Whether the provider keeps `answer` back while something is locked.
fn refused<T>(answer: Result<T, Error>) -> Result<bool, Error> {
    match answer {
        Err(error) if is(&error, IS_LOCKED) => Ok(true),
        answer => answer.map(|_| false),
    }
}

fn is(error: &Error, name: &str) -> bool {
    matches!(error, Error::Dbus(error) if error.name() == Some(name))
}

fn attributes_of<'a>(service: &'a str, user: &'a str) -> HashMap<&'a str, &'a str> {
    HashMap::from([("service", service), ("username", user)])
}

/// When `collection` was made, which the client doesn't offer.
fn created(collection: &Collection<'_>) -> Result<u64, Error> {
    use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;

    let bus = Connection::new_session()?;
    let proxy = bus.with_proxy(PROVIDER, &*collection.path, Duration::from_secs(2));
    Ok(proxy.get("org.freedesktop.Secret.Collection", "Created")?)
}

/// Has the user unlock what may hide the item of `user` under `service`, so
/// that a search finds the item if it's there. Shows no prompt when the
/// provider can say so itself.
pub(super) fn reveal(service: &str, user: &str) -> keyring::Result<()> {
    let provider = SecretService::connect(EncryptionType::Plain).map_err(decode_error)?;
    match hidden(&provider, service, user)? {
        None => return Ok(()),
        Some(Hidden::Keyring(keyring)) => keyring.unlock().map_err(decode_error)?,
        Some(Hidden::Database) => {
            let asked = Instant::now();
            search_until_answered(service, user).map_err(decode_error)?;
            // It didn't ask, as when its settings say so.
            if asked.elapsed() < SOONEST_ANSWER {
                match provider.get_default_collection() {
                    Ok(database) => database.unlock().map_err(decode_error)?,
                    // KWallet without a wallet.
                    Err(Error::NoResult) => return Ok(()),
                    Err(error) => return Err(decode_error(error)),
                }
            }
        }
    }
    // KeePassXC's search doesn't say when the user dismissed its dialog.
    match hidden(&provider, service, user)? {
        None => Ok(()),
        Some(_) => Err(decode_error(Error::Locked)),
    }
}

/// Searches the way KeePassXC supports apps that don't unlock a database first:
/// it lets the user choose which one to unlock, and answers once they're done.
fn search_until_answered(service: &str, user: &str) -> Result<(), Error> {
    // libdbus waits forever then.
    const NO_LIMIT: Duration = Duration::from_millis(i32::MAX as u64);

    let bus = Connection::new_session()?;
    let proxy = bus.with_proxy(PROVIDER, "/org/freedesktop/secrets", NO_LIMIT);
    let _: (Vec<Path<'static>>, Vec<Path<'static>>) = proxy.method_call(
        "org.freedesktop.Secret.Service",
        "SearchItems",
        (attributes_of(service, user),),
    )?;
    Ok(())
}

/// Whether the provider would show a prompt before it read, or stored when
/// `storing`, the item of `user` under `service`. Shows none itself.
pub(super) fn would_prompt(service: &str, user: &str, storing: bool) -> keyring::Result<bool> {
    let provider = SecretService::connect(EncryptionType::Plain).map_err(decode_error)?;
    if hidden(&provider, service, user)?.is_some() {
        return Ok(true);
    }
    let items = provider
        .search_items(attributes_of(service, user))
        .map_err(decode_error)?;
    if !items.locked.is_empty() || !storing || !items.unlocked.is_empty() {
        return Ok(!items.locked.is_empty());
    }
    // A new item goes into the default collection, made first if there is none.
    match provider.get_default_collection() {
        Ok(collection) => collection.is_locked().map_err(decode_error),
        Err(Error::NoResult) => Ok(true),
        Err(error) => Err(decode_error(error)),
    }
}

/// Whether `error` says that the user left the keyring closed, or that no
/// prompt could be shown, which the Secret Service reports the same way.
pub(super) fn left_closed(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::CredentialStoreUnavailable(reason)
            if reason == DISMISSED || reason.starts_with(LOCKED)
    )
}

/// Explain a Secret Service failure that keyring passed on, keeping the D-Bus
/// error for bug reports. `None` when the Secret Service client did not raise
/// `cause`.
pub(super) fn unavailable_reason(
    cause: &(dyn std::error::Error + Send + Sync + 'static),
) -> Option<String> {
    Some(match cause.downcast_ref::<Error>()? {
        Error::Dbus(error) => {
            let name = error.name().unwrap_or_default();
            let reason = match name {
                "org.freedesktop.DBus.Error.ServiceUnknown" => NO_PROVIDER,
                // A provider that is installed but fails to start: dbus-broker
                // reports NameHasNoOwner, dbus-daemon a Spawn error.
                "org.freedesktop.DBus.Error.NameHasNoOwner" => FAILED_TO_START,
                _ if name.starts_with("org.freedesktop.DBus.Error.Spawn.") => FAILED_TO_START,
                IS_LOCKED => LOCKED,
                _ => "the keyring service failed",
            };
            match (error.name(), error.message()) {
                (Some(name), Some(message)) => format!("{reason} ({name}: {message})"),
                (Some(detail), None) | (None, Some(detail)) => format!("{reason} ({detail})"),
                (None, None) => reason.into(),
            }
        }
        Error::Unavailable => NO_PROVIDER.into(),
        Error::Prompt => DISMISSED.into(),
        Error::Locked => LOCKED.into(),
        Error::NoResult => "the keyring service has no default keyring; choose one as the default \
                            in your keyring manager and try again"
            .into(),
        other => format!("the keyring service failed ({other})"),
    })
}
