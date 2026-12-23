//! The freedesktop Secret Service. An [`Entry`] is the item that keyring keeps
//! for the same service and user name.
//!
//! keyring opens a connection to the bus for every call. KeePassXC asks the
//! user before an app may use an entry, and keeps the answer until the app's
//! connection closes, so it asked before every read (#1434). Like libsecret,
//! this makes all calls over one connection, open for as long as the app runs.
//!
//! keyring also stores items in the collection behind the `default` alias, and
//! a session without one, such as a compositor started without the PAM keyring
//! module, makes every store fail. libsecret and oo7 create the collection on
//! first use instead, and the provider asks the user to choose its password;
//! this does the same.
//!
//! And keyring expects a search to find the items of a locked collection, as
//! it does with GNOME Keyring and KWallet. KeePassXC and oo7 can't look into
//! one and find nothing, so a saved password would count as missing.
//! [`reveal`] has the user unlock it before anything is looked for.

use crate::accounts::credentials::prompts::{SOONEST_ANSWER, lock};
use crate::error::CoreError;
use dbus::Path;
use dbus::arg::{AppendAll, Get, PropMap, ReadAll, RefArg, Variant};
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
use dbus::blocking::{Connection, Proxy};
use dbus::message::MessageType;
use keyring::secret_service::SsCredential;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PROVIDER: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const SESSION: &str = "org.freedesktop.Secret.Session";

/// How long the provider, which may have to start first, gets to answer a
/// call. The limit of D-Bus itself, and so of most apps.
const ANSWER_LIMIT: Duration = Duration::from_secs(25);

/// For what the user answers. libdbus waits forever then.
const NO_LIMIT: Duration = Duration::from_millis(i32::MAX as u64);

/// How the provider refuses what it can't do or tell while something is locked.
const IS_LOCKED: &str = "org.freedesktop.Secret.Error.IsLocked";

/// How the bus reports that the provider didn't answer in time.
const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";

/// What libsecret names the collection it creates for the alias.
const DEFAULT_COLLECTION_LABEL: &str = "Default keyring";

const NO_PROVIDER: &str = "no keyring service is running; install or start one that provides \
                           the Secret Service, such as GNOME Keyring, KWallet or KeePassXC, and \
                           try again";
const FAILED_TO_START: &str = "the keyring service failed to start";
const NO_DEFAULT: &str = "the keyring service has no default keyring; choose one as the default \
                          in your keyring manager and try again";
const LOCKED: &str = "the keyring is locked; unlock it and try again";
const DISMISSED: &str = "the keyring prompt was dismissed; try again and unlock or create the \
                         keyring when asked";
const NOT_SHOWN: &str = "the keyring prompt could not be shown; try again, or unlock or create \
                         the keyring in your keyring manager";
const DENIED: &str = "the keyring denied access; try again and allow it when asked, or restart \
                      Flectar Mail if it doesn't ask";

/// Why a call came to nothing though no other program failed.
#[derive(Debug)]
struct Reason(&'static str);

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Reason {}

fn no_access(reason: &'static str) -> keyring::Error {
    keyring::Error::NoStorageAccess(Box::new(Reason(reason)))
}

fn failed(error: dbus::Error) -> keyring::Error {
    keyring::Error::PlatformFailure(Box::new(error))
}

/// The reason of ours that `error` gives, if any.
fn reason(error: &keyring::Error) -> Option<&'static str> {
    match error {
        keyring::Error::NoStorageAccess(cause) => {
            cause.downcast_ref::<Reason>().map(|reason| reason.0)
        }
        _ => None,
    }
}

/// Whether the provider or the bus answered with the D-Bus error `name`.
fn is(error: &keyring::Error, name: &str) -> bool {
    matches!(
        error,
        keyring::Error::PlatformFailure(cause)
            if cause.downcast_ref::<dbus::Error>().and_then(dbus::Error::name) == Some(name)
    )
}

/// The app's connection to the bus. KeePassXC takes every other one for another
/// app.
static CONNECTION: Mutex<Option<Connection>> = Mutex::new(None);

/// Runs `call` over the app's connection, once the calls before it are done.
fn with_provider<T>(call: impl FnOnce(&Provider<'_>) -> keyring::Result<T>) -> keyring::Result<T> {
    let mut connection = lock(&CONNECTION);
    let is_open = |bus: &Connection| bus.channel().read_write(Some(Duration::ZERO)).is_ok();
    let bus = match connection.take().filter(is_open) {
        Some(bus) => bus,
        None => connect()?,
    };
    call(&Provider(connection.insert(bus)))
}

fn connect() -> keyring::Result<Connection> {
    Connection::new_session().map_err(failed)
}

/// Something of the provider's, such as a keyring, an item in one or a prompt.
type Object = Path<'static>;

/// A secret on the bus: its session, parameters, value and content type.
type Secret = (Object, Vec<u8>, Vec<u8>, String);

/// The program that keeps the keyrings, such as GNOME Keyring.
struct Provider<'a>(&'a Connection);

impl Provider<'_> {
    fn proxy<'p>(&self, object: &'p str, limit: Duration) -> Proxy<'p, &Connection> {
        self.0.with_proxy(PROVIDER, object, limit)
    }

    fn call<R: ReadAll>(
        &self,
        object: &str,
        interface: &str,
        method: &str,
        arguments: impl AppendAll,
    ) -> keyring::Result<R> {
        self.proxy(object, ANSWER_LIMIT)
            .method_call(interface, method, arguments)
            .map_err(failed)
    }

    fn property<T: for<'p> Get<'p> + 'static>(
        &self,
        object: &str,
        interface: &str,
        name: &str,
    ) -> keyring::Result<T> {
        self.proxy(object, ANSWER_LIMIT)
            .get(interface, name)
            .map_err(failed)
    }

    /// The collection behind the `default` alias, if there is one.
    fn default_keyring(&self) -> keyring::Result<Option<Object>> {
        let (keyring,): (Object,) = self.call(ROOT, SERVICE, "ReadAlias", ("default",))?;
        Ok((!is_none(&keyring)).then_some(keyring))
    }

    /// The same, created first if there is none. The provider has the user
    /// choose the new keyring's password then.
    fn default_or_new_keyring(&self) -> keyring::Result<Object> {
        if let Some(keyring) = self.default_keyring()? {
            return Ok(keyring);
        }
        let label = property(COLLECTION, "Label", DEFAULT_COLLECTION_LABEL.to_owned());
        let arguments = (PropMap::from([label]), "default");
        let (_, prompt): (Object, Object) =
            self.call(ROOT, SERVICE, "CreateCollection", arguments)?;
        self.show(&prompt)?;
        self.default_keyring()?.ok_or_else(|| no_access(NO_DEFAULT))
    }

    fn keyring_locked(&self, keyring: &str) -> keyring::Result<bool> {
        self.property(keyring, COLLECTION, "Locked")
    }

    fn item_locked(&self, item: &str) -> keyring::Result<bool> {
        self.property(item, ITEM, "Locked")
    }

    /// The open and the locked items with `attributes`.
    fn search(
        &self,
        attributes: HashMap<&str, &str>,
    ) -> keyring::Result<(Vec<Object>, Vec<Object>)> {
        self.call(ROOT, SERVICE, "SearchItems", (attributes,))
    }

    /// Unlocks keyrings or items. The provider may need the user for that.
    fn unlock(&self, objects: Vec<Object>) -> keyring::Result<()> {
        let (_, prompt): (Vec<Object>, Object) = self.call(ROOT, SERVICE, "Unlock", (objects,))?;
        self.show(&prompt)
    }

    /// Shows the prompt that a call came back with, if any, and waits until the
    /// user has answered it.
    fn show(&self, prompt: &Object) -> keyring::Result<()> {
        if is_none(prompt) {
            return Ok(());
        }
        let signals = [
            format!(
                "type='signal',sender='{PROVIDER}',interface='{PROMPT}',member='Completed',\
                 path='{prompt}'"
            ),
            format!(
                "type='signal',sender='org.freedesktop.DBus',\
                 interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{PROVIDER}'"
            ),
        ];
        let asked = Instant::now();
        let dismissed = signals
            .iter()
            .try_for_each(|signal| self.0.add_match_no_cb(signal).map_err(failed))
            .and_then(|()| self.dismissed(prompt));
        for signal in &signals {
            let _ = self.0.remove_match_no_cb(signal);
        }
        match dismissed? {
            false => Ok(()),
            true if asked.elapsed() < SOONEST_ANSWER => Err(no_access(NOT_SHOWN)),
            true => Err(no_access(DISMISSED)),
        }
    }

    /// Shows `prompt`, and tells whether the user dismissed it.
    fn dismissed(&self, prompt: &Object) -> keyring::Result<bool> {
        // What came in late for an earlier prompt says nothing about this one.
        while self.0.channel().pop_message().is_some() {}
        let () = self.call(prompt, PROMPT, "Prompt", ("",))?;
        loop {
            let message = self.0.channel().blocking_pop_message(NO_LIMIT);
            let Some(signal) = message
                .map_err(failed)?
                .filter(|message| message.msg_type() == MessageType::Signal)
            else {
                continue;
            };
            match signal.member().as_deref() {
                Some("Completed") if signal.path().as_ref() == Some(prompt) => {
                    return signal.read1().map_err(|error| failed(error.into()));
                }
                // The provider has quit, and its prompt with it.
                Some("NameOwnerChanged") => return Ok(true),
                _ => {}
            }
        }
    }

    /// Runs `call` with a session to pass secrets in. The provider forgets its
    /// sessions when it restarts, and KeePassXC those of an app that the user
    /// disconnects there, so each call has its own.
    fn in_session<T>(
        &self,
        call: impl FnOnce(&Object) -> keyring::Result<T>,
    ) -> keyring::Result<T> {
        let (_, session): (Variant<Box<dyn RefArg>>, Object) =
            self.call(ROOT, SERVICE, "OpenSession", ("plain", Variant("")))?;
        let result = call(&session);
        let _: keyring::Result<()> = self.call(&session, SESSION, "Close", ());
        result
    }

    /// Where the provider may hide the item of `user` under `service`, without
    /// showing a prompt. `None` if it can say itself whether it has the item.
    fn hidden(&self, service: &str, user: &str) -> keyring::Result<Option<Hidden>> {
        let default = self.default_keyring()?;
        match self.hiding_place(default, service, user) {
            // A provider without all these properties is neither of the two. One
            // that didn't answer in time may be.
            Err(error) if !is(&error, NO_REPLY) => Ok(None),
            place => place,
        }
    }

    fn hiding_place(
        &self,
        default: Option<Object>,
        service: &str,
        user: &str,
    ) -> keyring::Result<Option<Hidden>> {
        if let Some(keyring) = default {
            if !self.keyring_locked(&keyring)? {
                return Ok(None);
            }
            let items: Vec<Object> = self.property(&keyring, COLLECTION, "Items")?;
            if let Some(first) = items.first() {
                let attributes: keyring::Result<HashMap<String, String>> =
                    self.property(first, ITEM, "Attributes");
                if !refused(attributes)? {
                    return Ok(None);
                }
                // Another keyring that's open may have it.
                let (open, locked) = self.search(attributes_of(service, user))?;
                let nowhere = open.is_empty() && locked.is_empty();
                return Ok(nowhere.then_some(Hidden::Keyring(keyring)));
            }
        }
        // Like KeePassXC, this is content with one open database.
        let keyrings: Vec<Object> = self.property(ROOT, SERVICE, "Collections")?;
        for keyring in keyrings {
            let created = || self.property::<u64>(&keyring, COLLECTION, "Created");
            if !self.keyring_locked(&keyring)? || !refused(created())? {
                return Ok(None);
            }
        }
        Ok(Some(Hidden::Database))
    }
}

/// Whether the provider had no object to name.
fn is_none(object: &Object) -> bool {
    **object == *"/"
}

/// What the user has to unlock before the provider can look for an item.
enum Hidden {
    /// This keyring. oo7 lists the items of a locked one, but not the
    /// attributes that a search goes by.
    Keyring(Object),
    /// One of KeePassXC's databases, or it has none open. It tells nothing but
    /// the name of a locked one, not even whether other apps may use it.
    Database,
}

/// Whether the provider keeps `answer` back while something is locked.
fn refused<T>(answer: keyring::Result<T>) -> keyring::Result<bool> {
    match answer {
        Err(error) if is(&error, IS_LOCKED) => Ok(true),
        answer => answer.map(|_| false),
    }
}

fn attributes_of<'a>(service: &'a str, user: &'a str) -> HashMap<&'a str, &'a str> {
    HashMap::from([("service", service), ("username", user)])
}

/// Has the user unlock what may hide the item of `user` under `service`, so
/// that a search finds the item if it's there. Shows no prompt when the
/// provider can say so itself.
pub(super) fn reveal(service: &str, user: &str) -> keyring::Result<()> {
    with_provider(|provider| {
        match provider.hidden(service, user)? {
            None => return Ok(()),
            Some(Hidden::Keyring(keyring)) => provider.unlock(vec![keyring])?,
            Some(Hidden::Database) => {
                // KeePassXC supports apps that don't unlock a database first.
                // Its search lets the user choose which one to unlock, and
                // answers once they're done.
                let asked = Instant::now();
                let _: (Vec<Object>, Vec<Object>) = provider
                    .proxy(ROOT, NO_LIMIT)
                    .method_call(SERVICE, "SearchItems", (attributes_of(service, user),))
                    .map_err(failed)?;
                // It didn't ask, as when its settings say so.
                if asked.elapsed() < SOONEST_ANSWER {
                    match provider.default_keyring()? {
                        Some(database) => provider.unlock(vec![database])?,
                        // KWallet without a wallet.
                        None => return Ok(()),
                    }
                }
            }
        }
        // KeePassXC's search doesn't say when the user dismissed its dialog.
        match provider.hidden(service, user)? {
            None => Ok(()),
            Some(_) => Err(no_access(LOCKED)),
        }
    })
}

/// Whether the provider would show a prompt before it read, or stored when
/// `storing`, the item of `user` under `service`. Shows none itself.
pub(super) fn would_prompt(service: &str, user: &str, storing: bool) -> keyring::Result<bool> {
    with_provider(|provider| {
        if provider.hidden(service, user)?.is_some() {
            return Ok(true);
        }
        let (open, locked) = provider.search(attributes_of(service, user))?;
        if !locked.is_empty() || !storing || !open.is_empty() {
            return Ok(!locked.is_empty());
        }
        // A new item goes into the default collection, made first if there is
        // none.
        match provider.default_keyring()? {
            Some(keyring) => provider.keyring_locked(&keyring),
            None => Ok(true),
        }
    })
}

/// An item, named by the attributes and the label that keyring gives it. Has
/// the methods of [`keyring::Entry`] that credentials take.
pub(super) struct Entry(SsCredential);

impl Entry {
    pub(super) fn new(service: &str, user: &str) -> keyring::Result<Self> {
        SsCredential::new_with_target(None, service, user).map(Self)
    }

    pub(super) fn get_password(&self) -> keyring::Result<String> {
        with_provider(|provider| {
            let item = self.unlocked(provider)?;
            let ((_, _, secret, _),): (Secret,) = provider
                .in_session(|session| provider.call(&item, ITEM, "GetSecret", (session,)))?;
            String::from_utf8(secret)
                .map_err(|error| keyring::Error::BadEncoding(error.into_bytes()))
        })
    }

    pub(super) fn set_password(&self, secret: &str) -> keyring::Result<()> {
        with_provider(|provider| {
            let item = match self.unlocked(provider) {
                Err(keyring::Error::NoEntry) => return self.create(provider, secret),
                item => item?,
            };
            provider.in_session(|session| {
                let secret = on_the_bus(session, secret);
                provider.call(&item, ITEM, "SetSecret", (secret,))
            })
        })
    }

    pub(super) fn delete_credential(&self) -> keyring::Result<()> {
        with_provider(|provider| {
            // KeePassXC lets an app delete an item that it may not use.
            let (item, _) = self.in_open_keyring(provider)?;
            let (prompt,): (Object,) = provider.call(&item, ITEM, "Delete", ())?;
            provider.show(&prompt)
        })
    }

    /// Stores a new item in the default keyring.
    fn create(&self, provider: &Provider<'_>, secret: &str) -> keyring::Result<()> {
        let keyring = provider.default_or_new_keyring()?;
        if provider.keyring_locked(&keyring)? {
            provider.unlock(vec![keyring.clone()])?;
        }
        let properties = PropMap::from([
            property(ITEM, "Label", self.0.label.clone()),
            property(ITEM, "Attributes", self.0.attributes.clone()),
        ]);
        provider.in_session(|session| {
            let replace = true;
            let arguments = (properties, on_the_bus(session, secret), replace);
            let (_, prompt): (Object, Object) =
                provider.call(&keyring, COLLECTION, "CreateItem", arguments)?;
            provider.show(&prompt)
        })
    }

    /// The item, once the app may use it.
    fn unlocked(&self, provider: &Provider<'_>) -> keyring::Result<Object> {
        let (item, locked) = self.in_open_keyring(provider)?;
        if !locked {
            return Ok(item);
        }
        // KeePassXC asks whether the app may use an item. All the profile's go
        // into one question.
        let (_, mut items) = provider.search(self.attributes(&["service"]))?;
        items.retain(|other| keyring_of(other) == keyring_of(&item));
        let denied = match provider.unlock(items) {
            Ok(()) => false,
            // It counts as dismissed unless the user allows them all.
            Err(error) if reason(&error).is_some() => true,
            Err(error) => return Err(error),
        };
        if provider.item_locked(&item)? {
            return Err(no_access(DENIED));
        }
        DENIED_OTHERS.set(denied);
        Ok(item)
    }

    /// The item, once the user has unlocked its keyring, and whether the item
    /// itself is still locked.
    fn in_open_keyring(&self, provider: &Provider<'_>) -> keyring::Result<(Object, bool)> {
        let (item, locked) = self.find(provider)?;
        if locked && provider.keyring_locked(keyring_of(&item)).unwrap_or(true) {
            provider.unlock(vec![item.clone()])?;
            return Ok((item, false));
        }
        Ok((item, locked))
    }

    /// The item, and whether it's locked. Shows no prompt.
    fn find(&self, provider: &Provider<'_>) -> keyring::Result<(Object, bool)> {
        let (open, locked) =
            provider.search(self.attributes(&["service", "username", "target"]))?;
        let open = open.into_iter().map(|item| (item, false));
        let locked = locked.into_iter().map(|item| (item, true));
        let mut found: Vec<_> = open.chain(locked).collect();
        match found.len() {
            0 => Err(keyring::Error::NoEntry),
            1 => Ok(found.remove(0)),
            _ => Err(keyring::Error::Ambiguous(
                found
                    .iter()
                    .map(|_| Box::new(self.0.clone()) as _)
                    .collect(),
            )),
        }
    }

    fn attributes<'a>(&'a self, names: &[&'a str]) -> HashMap<&'a str, &'a str> {
        names
            .iter()
            .map(|name| (*name, self.0.attributes[*name].as_str()))
            .collect()
    }
}

/// The keyring that an item is in, which its path starts with.
fn keyring_of(item: &str) -> &str {
    item.rsplit_once('/').map_or(item, |(keyring, _)| keyring)
}

fn property(
    interface: &str,
    name: &str,
    value: impl RefArg + 'static,
) -> (String, Variant<Box<dyn RefArg>>) {
    (format!("{interface}.{name}"), Variant(Box::new(value)))
}

fn on_the_bus<'a>(
    session: &'a Object,
    secret: &'a str,
) -> (&'a Object, &'a [u8], &'a [u8], &'a str) {
    (session, &[], secret.as_bytes(), "text/plain")
}

/// Whether there is a collection behind the `default` alias.
pub(super) fn default_collection_exists() -> keyring::Result<bool> {
    with_provider(|provider| Ok(provider.default_keyring()?.is_some()))
}

/// Whether the collection behind the `default` alias exists and is locked.
/// Neither creates nor unlocks it, so no prompt appears. Nor does it wait for
/// one that a call over the app's connection shows.
pub(super) fn default_collection_locked() -> keyring::Result<bool> {
    let bus = connect()?;
    let provider = Provider(&bus);
    match provider.default_keyring()? {
        Some(keyring) => provider.keyring_locked(&keyring),
        None => Ok(false),
    }
}

thread_local! {
    /// Whether the user, when this thread's call had KeePassXC ask, allowed the
    /// call's item but not all the others.
    static DENIED_OTHERS: Cell<bool> = const { Cell::new(false) };
}

/// The error for the items that the user left out when the last call on this
/// thread had KeePassXC ask, if there are any.
pub(super) fn denied_others() -> Option<CoreError> {
    DENIED_OTHERS
        .take()
        .then(|| CoreError::CredentialStoreUnavailable(DENIED.into()))
}

/// Whether `error` says that the user left the keyring closed.
pub(super) fn left_closed(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::CredentialStoreUnavailable(reason)
            if reason == DISMISSED || reason == DENIED || reason.starts_with(LOCKED)
    )
}

/// Explain why a call failed, keeping the D-Bus error for bug reports. `None`
/// when `cause` isn't from here.
pub(super) fn unavailable_reason(
    cause: &(dyn std::error::Error + Send + Sync + 'static),
) -> Option<String> {
    if let Some(reason) = cause.downcast_ref::<Reason>() {
        return Some(reason.to_string());
    }
    let error = cause.downcast_ref::<dbus::Error>()?;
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
    Some(match (error.name(), error.message()) {
        (Some(name), Some(message)) => format!("{reason} ({name}: {message})"),
        (Some(detail), None) | (None, Some(detail)) => format!("{reason} ({detail})"),
        (None, None) => reason.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bus(name: &str, message: &str) -> keyring::Error {
        failed(dbus::Error::new_custom(name, message))
    }

    #[test]
    fn failures_say_what_to_fix() {
        let explain = |error: keyring::Error| match CoreError::from(error) {
            CoreError::CredentialStoreUnavailable(reason) => reason,
            other => panic!("unexpected error: {other:?}"),
        };
        assert_eq!(
            explain(bus(
                "org.freedesktop.DBus.Error.ServiceUnknown",
                "The name org.freedesktop.secrets was not provided by any .service files"
            )),
            "no keyring service is running; install or start one that provides the Secret \
             Service, such as GNOME Keyring, KWallet or KeePassXC, and try again \
             (org.freedesktop.DBus.Error.ServiceUnknown: The name org.freedesktop.secrets was \
             not provided by any .service files)"
        );
        assert_eq!(
            explain(bus(
                "org.freedesktop.DBus.Error.Spawn.ChildExited",
                "Process org.freedesktop.secrets exited with status 1"
            )),
            "the keyring service failed to start (org.freedesktop.DBus.Error.Spawn.ChildExited: \
             Process org.freedesktop.secrets exited with status 1)"
        );
        assert_eq!(
            explain(bus(
                "org.freedesktop.DBus.Error.NameHasNoOwner",
                "Could not activate remote peer 'org.freedesktop.secrets': unit failed"
            )),
            "the keyring service failed to start (org.freedesktop.DBus.Error.NameHasNoOwner: \
             Could not activate remote peer 'org.freedesktop.secrets': unit failed)"
        );
        assert_eq!(
            explain(bus(
                IS_LOCKED,
                "Cannot create an item in a locked collection"
            )),
            "the keyring is locked; unlock it and try again \
             (org.freedesktop.Secret.Error.IsLocked: Cannot create an item in a locked collection)"
        );
        assert_eq!(
            explain(bus(NO_REPLY, "Did not receive a reply")),
            "the keyring service failed (org.freedesktop.DBus.Error.NoReply: Did not receive a \
             reply)"
        );
        for reason in [LOCKED, DISMISSED, NOT_SHOWN, DENIED, NO_DEFAULT] {
            assert_eq!(explain(no_access(reason)), reason);
        }
    }

    #[test]
    fn only_the_user_leaves_a_keyring_closed() {
        let left_closed = |error| left_closed(&CoreError::from(error));
        for reason in [LOCKED, DISMISSED, DENIED] {
            assert!(left_closed(no_access(reason)), "{reason}");
        }
        assert!(left_closed(bus(IS_LOCKED, "failed")));
        for reason in [NOT_SHOWN, NO_DEFAULT] {
            assert!(!left_closed(no_access(reason)), "{reason}");
        }
        assert!(!left_closed(bus(
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "failed"
        )));
        assert!(!left_closed(bus(NO_REPLY, "failed")));
        assert!(!left_closed(keyring::Error::NoEntry));
    }
}
