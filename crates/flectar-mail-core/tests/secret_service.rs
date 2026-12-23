//! Desktop credential storage against a stand-in Secret Service on a private
//! D-Bus. A session without a default collection gets one through the
//! provider's prompt, as libsecret creates it, and a missing provider or a
//! dismissed prompt is named in the error. A prompt the user dismissed stays
//! away until they need the keyring again. A provider that can't look into a
//! locked keyring has it unlocked first, and one that asks whether the app may
//! use its items asks once. Profiles that share the keyring keep their secrets
//! apart. Asking whether the default keyring is locked shows no prompt. The bus
//! needs `dbus-daemon`; CI fails instead of skipping without it.
#![cfg(secret_service)]

use dbus::arg::{PropMap, RefArg, Variant};
use dbus::channel::Channel;
use dbus::message::MessageType;
use dbus::strings::ErrorName;
use dbus::{Message, Path};
use flectar_mail_core::accounts::credentials::{CredentialStore, Slot, SystemCredentialStore};
use flectar_mail_core::config::Paths;
use flectar_mail_core::error::CoreError;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Long enough for the answer to a prompt to be the user's.
const A_MOMENT: Duration = Duration::from_millis(700);

/// The Secret Service's secret: session, parameters, value and content type.
type Secret<'a> = (Path<'a>, Vec<u8>, Vec<u8>, String);

/// A private session bus with no activatable services.
struct Bus {
    daemon: Child,
    address: String,
    _directory: tempfile::TempDir,
}

impl Bus {
    fn start() -> Option<Self> {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("session.conf");
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                directory.path().join("bus").display()
            ),
        )
        .unwrap();
        let mut daemon = match Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
        {
            Ok(daemon) => daemon,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => panic!("could not start dbus-daemon: {error}"),
        };
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim().to_owned();
        assert!(!address.is_empty(), "dbus-daemon printed no address");
        Some(Self {
            daemon,
            address,
            _directory: directory,
        })
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// The stand-in provider's keyring. It's GNOME Keyring's unless it hides what
/// it locks away.
struct Keyring {
    hides: Option<Hides>,
    /// KeePassXC asks whether an app may use an item, and gets this answer.
    access: Option<Answer>,
    /// What KeePassXC remembers of that, by the app's address on the bus and
    /// the item.
    decisions: HashMap<(String, String), Access>,
    /// The sessions that apps pass secrets in.
    sessions: HashSet<String>,
    /// The next call of this method gets no answer in time.
    silent_on: Option<&'static str>,
    /// The next call of this method takes the provider a moment.
    slow_on: Option<&'static str>,
    /// Whether the user dismisses the provider's prompts.
    dismiss_prompts: bool,
    /// How long the user takes to answer one.
    answer_after: Duration,
    /// The collection behind the `default` alias.
    default: Option<Collection>,
    /// One that's always open: the session's, or a second KeePassXC database.
    other: Option<Collection>,
    /// The label and alias of every CreateCollection call.
    created: Vec<(String, String)>,
    /// What each prompt asks for that isn't shown yet.
    prompts: HashMap<String, Request>,
    /// The prompts on the screen, and when the user answers each.
    open: Vec<(Instant, String, Request)>,
    /// A search that KeePassXC answers once the user is done with its dialog.
    search: Option<(Instant, Message, HashMap<String, String>)>,
    /// How many prompts the user has seen.
    shown: usize,
    objects: usize,
}

/// How a provider keeps back what's in a locked collection.
#[derive(Clone, Copy, PartialEq)]
enum Hides {
    /// KeePassXC tells nothing but its name. While none is open, a search shows
    /// a dialog to unlock one, unless its settings say otherwise.
    Everything { search_asks: bool },
    /// oo7 lists the items without their attributes, and finds none.
    Attributes,
}

/// The user's answer for an item with these attributes.
type Answer = fn(&HashMap<String, String>) -> Access;

#[derive(Clone, Copy, PartialEq)]
enum Access {
    Allowed,
    /// Without "Remember", for one use.
    AllowedOnce,
    /// They untick it, which decides nothing.
    LeftOut,
    Denied,
}

enum Request {
    /// The password of a new collection with this label and alias.
    Create(String, String),
    /// The password of the default collection.
    Unlock(Vec<Path<'static>>),
    /// Whether the app at this address may use these items.
    Access(String, Vec<Path<'static>>),
}

struct Collection {
    path: String,
    label: String,
    locked: bool,
    items: Vec<Item>,
}

impl Collection {
    fn new(name: &str) -> Self {
        Self {
            path: format!("/org/freedesktop/secrets/collection/{name}"),
            label: name.into(),
            locked: false,
            items: Vec::new(),
        }
    }

    fn search(&self, query: &HashMap<String, String>) -> Vec<Path<'static>> {
        self.items
            .iter()
            .filter(|item| {
                query
                    .iter()
                    .all(|(key, value)| item.attributes.get(key) == Some(value))
            })
            .map(|item| Path::from(item.path.clone()))
            .collect()
    }
}

struct Item {
    path: String,
    attributes: HashMap<String, String>,
    secret: Vec<u8>,
}

impl Default for Keyring {
    fn default() -> Self {
        Self {
            hides: None,
            access: None,
            decisions: HashMap::new(),
            sessions: HashSet::new(),
            silent_on: None,
            slow_on: None,
            dismiss_prompts: false,
            answer_after: Duration::ZERO,
            default: None,
            other: Some(Collection::new("session")),
            created: Vec::new(),
            prompts: HashMap::new(),
            open: Vec::new(),
            search: None,
            shown: 0,
            objects: 0,
        }
    }
}

impl Keyring {
    /// A keyring whose default collection exists and is unlocked.
    fn with_default_collection() -> Self {
        Self {
            default: Some(Collection::new("login")),
            ..Self::default()
        }
    }

    fn lock(&mut self) {
        self.default.as_mut().unwrap().locked = true;
    }

    fn unlock(&mut self) {
        self.default.as_mut().unwrap().locked = false;
    }

    fn locked(&self) -> bool {
        self.default
            .as_ref()
            .is_some_and(|collection| collection.locked)
    }

    /// How many prompts the user saw since the last call.
    fn prompts_seen(&mut self) -> usize {
        std::mem::take(&mut self.shown)
    }

    fn object_path(&mut self, parent: &str) -> String {
        self.objects += 1;
        format!("{parent}/o{}", self.objects)
    }

    /// Whether the app at `client` may use what's at `path`, once its
    /// collection is open.
    fn allows(&self, client: &str, path: &str) -> bool {
        let decision = self.decisions.get(&(client.into(), path.into()));
        self.access.is_none() || matches!(decision, Some(Access::Allowed | Access::AllowedOnce))
    }

    /// The open and the locked items that match `query`.
    fn search(&self, client: &str, query: &HashMap<String, String>) -> [Vec<Path<'static>>; 2] {
        let mut found = [Vec::new(), Vec::new()];
        for collection in self.default.iter().chain(&self.other) {
            if !collection.locked {
                let (open, locked): (Vec<_>, Vec<_>) = collection
                    .search(query)
                    .into_iter()
                    .partition(|item| self.allows(client, item));
                found[0].extend(open);
                found[1].extend(locked);
            } else if self.hides.is_none() {
                found[1].extend(collection.search(query));
            }
        }
        found
    }

    fn item(&mut self, path: &str) -> &mut Item {
        self.default
            .iter_mut()
            .chain(&mut self.other)
            .flat_map(|collection| &mut collection.items)
            .find(|item| item.path == path)
            .expect("a stored item")
    }

    /// Whether the collection or item at `path` is locked.
    fn locks(&self, path: &str) -> bool {
        self.default
            .as_ref()
            .is_some_and(|default| default.locked && path.starts_with(&default.path))
    }

    /// The value of a property, or `None` while the provider keeps it back.
    fn property(
        &mut self,
        client: &str,
        (interface, property): (&str, &str),
        path: &str,
    ) -> Option<Box<dyn RefArg>> {
        let locked = self.locks(path);
        let hides = self.hides.filter(|_| locked);
        let keeps_all = matches!(hides, Some(Hides::Everything { .. }));
        let paths = |paths: Vec<String>| -> Box<dyn RefArg> {
            Box::new(paths.into_iter().map(Path::from).collect::<Vec<_>>())
        };
        Some(match property {
            "Locked" if interface == "org.freedesktop.Secret.Item" => {
                Box::new(locked || !self.allows(client, path))
            }
            "Locked" => Box::new(locked),
            "Collections" => paths(
                self.default
                    .iter()
                    .chain(&self.other)
                    .map(|collection| collection.path.clone())
                    .collect(),
            ),
            "Created" if keeps_all => return None,
            "Created" => Box::new(0_u64),
            "Items" if keeps_all => paths(Vec::new()),
            "Items" => paths(
                self.default
                    .iter()
                    .chain(&self.other)
                    .filter(|collection| collection.path == path)
                    .flat_map(|collection| &collection.items)
                    .map(|item| item.path.clone())
                    .collect(),
            ),
            "Attributes" if hides.is_some() => return None,
            "Attributes" => Box::new(self.item(path).attributes.clone()),
            _ => panic!("the stand-in has no property {property}"),
        })
    }

    /// Answer a method call, followed by any signal it raises.
    fn answer(&mut self, call: &Message) -> Vec<Message> {
        let path = call.path().unwrap().to_string();
        let client = call.sender().unwrap().to_string();
        let interface = call.interface().map(|name| name.to_string());
        let member = call.member().unwrap().to_string();
        let error = |name: &str, message: &str| {
            call.error(&ErrorName::from(name), &CString::new(message).unwrap())
        };
        if self.silent_on.take_if(|silent| *silent == member).is_some() {
            // libdbus reports it the same way, once it has waited long enough.
            return vec![error(
                "org.freedesktop.DBus.Error.NoReply",
                "Did not receive a reply",
            )];
        }
        if self.slow_on.take_if(|slow| *slow == member).is_some() {
            std::thread::sleep(A_MOMENT);
        }
        let reply = call.method_return();
        let locked = || {
            error(
                "org.freedesktop.Secret.Error.IsLocked",
                "the collection is locked",
            )
        };
        let no_session = || error("org.freedesktop.Secret.Error.NoSession", "no such session");
        match (interface.as_deref().unwrap_or_default(), member.as_str()) {
            ("org.freedesktop.Secret.Service", "OpenSession") => {
                let session = self.object_path("/org/freedesktop/secrets/session");
                self.sessions.insert(session.clone());
                vec![reply.append2(Variant(String::new()), Path::from(session))]
            }
            ("org.freedesktop.Secret.Session", "Close") => {
                assert!(self.sessions.remove(&path), "an open session");
                vec![reply]
            }
            ("org.freedesktop.Secret.Service", "ReadAlias") => {
                let alias: &str = call.read1().unwrap();
                let collection = match (&self.default, alias) {
                    (Some(collection), "default") => collection.path.clone(),
                    _ => "/".into(),
                };
                vec![reply.append1(Path::from(collection))]
            }
            ("org.freedesktop.Secret.Service", "SearchItems") => {
                let query: HashMap<String, String> = call.read1().unwrap();
                if self.locked()
                    && self.other.is_none()
                    && self.hides == Some(Hides::Everything { search_asks: true })
                {
                    assert!(self.search.is_none(), "one dialog at a time");
                    self.shown += 1;
                    self.search = Some((Instant::now() + self.answer_after, reply, query));
                    return Vec::new();
                }
                let [open, locked] = self.search(&client, &query);
                vec![reply.append2(open, locked)]
            }
            ("org.freedesktop.Secret.Service", "Unlock") => {
                let objects: Vec<Path<'static>> = call.read1().unwrap();
                let request = if self.locked() {
                    Request::Unlock(objects)
                } else if objects.iter().all(|item| self.allows(&client, item)) {
                    return vec![reply.append2(objects, Path::from("/"))];
                } else {
                    Request::Access(client, objects)
                };
                let prompt = self.object_path("/org/freedesktop/secrets/prompt");
                self.prompts.insert(prompt.clone(), request);
                vec![reply.append2(Vec::<Path>::new(), Path::from(prompt))]
            }
            // GNOME Keyring and KWallet refuse these while it's locked.
            (
                "org.freedesktop.Secret.Collection" | "org.freedesktop.Secret.Item",
                "CreateItem" | "GetSecret" | "SetSecret" | "Delete",
            ) if self.locks(&path) => vec![locked()],
            ("org.freedesktop.Secret.Service", "CreateCollection") => {
                let (properties, alias): (PropMap, String) = call.read2().unwrap();
                let label = properties["org.freedesktop.Secret.Collection.Label"]
                    .0
                    .as_str()
                    .unwrap()
                    .to_owned();
                self.created.push((label.clone(), alias.clone()));
                let prompt = self.object_path("/org/freedesktop/secrets/prompt");
                self.prompts
                    .insert(prompt.clone(), Request::Create(label, alias));
                vec![reply.append2(Path::from("/"), Path::from(prompt))]
            }
            ("org.freedesktop.Secret.Prompt", "Prompt") => {
                // Dismissing one of several stops GNOME Keyring from showing
                // the others, and any later one until the next login.
                assert!(self.open.is_empty(), "one prompt at a time");
                let request = self.prompts.remove(&path).unwrap();
                let mut answer_at = Instant::now();
                // KeePassXC remembers what the user decided before.
                let decided = matches!(&request, Request::Access(client, items) if items.iter().all(
                    |item| self.decisions.contains_key(&(client.clone(), item.to_string())),
                ));
                if !decided {
                    self.shown += 1;
                    answer_at += self.answer_after;
                }
                self.open.push((answer_at, path, request));
                vec![reply]
            }
            ("org.freedesktop.DBus.Properties", "Get") => {
                let property: (&str, &str) = call.read2().unwrap();
                vec![match self.property(&client, property, &path) {
                    Some(value) => reply.append1(Variant(value)),
                    None => locked(),
                }]
            }
            ("org.freedesktop.Secret.Collection", "SearchItems") => {
                let query: HashMap<String, String> = call.read1().unwrap();
                let found = self
                    .default
                    .iter()
                    .filter(|collection| collection.path == path)
                    .filter(|collection| !collection.locked || self.hides.is_none())
                    .flat_map(|collection| collection.search(&query))
                    .collect::<Vec<_>>();
                vec![reply.append1(found)]
            }
            ("org.freedesktop.Secret.Collection", "CreateItem") => {
                let (properties, (session, _, secret, _), replace): (PropMap, Secret, bool) =
                    call.read3().unwrap();
                if !self.sessions.contains(&*session) {
                    return vec![no_session()];
                }
                let attributes =
                    string_map(&*properties["org.freedesktop.Secret.Item.Attributes"].0);
                let new_item = self.object_path(&path);
                let collection = self
                    .default
                    .as_mut()
                    .filter(|collection| collection.path == path)
                    .expect("items go into the default collection");
                let existing = collection
                    .items
                    .iter_mut()
                    .find(|item| replace && item.attributes == attributes);
                let item = match existing {
                    Some(item) => {
                        item.secret = secret;
                        item.path.clone()
                    }
                    None => {
                        collection.items.push(Item {
                            path: new_item.clone(),
                            attributes,
                            secret,
                        });
                        self.decisions
                            .insert((client, new_item.clone()), Access::Allowed);
                        new_item
                    }
                };
                vec![reply.append2(Path::from(item), Path::from("/"))]
            }
            ("org.freedesktop.Secret.Item", "GetSecret" | "SetSecret") => {
                if !self.allows(&client, &path) {
                    return vec![locked()];
                }
                let used = (client, path.clone());
                if self.decisions.get(&used) == Some(&Access::AllowedOnce) {
                    self.decisions.remove(&used);
                }
                let (session, new) = match call.read1::<Secret>() {
                    Ok((session, _, secret, _)) => (session, Some(secret)),
                    Err(_) => (call.read1().unwrap(), None),
                };
                if !self.sessions.contains(&*session) {
                    return vec![no_session()];
                }
                let secret = &mut self.item(&path).secret;
                if let Some(new) = new {
                    *secret = new;
                    return vec![reply];
                }
                vec![reply.append1((session, Vec::<u8>::new(), secret.clone(), "text/plain"))]
            }
            ("org.freedesktop.Secret.Item", "Delete") => {
                if let Some(collection) = self.default.as_mut() {
                    collection.items.retain(|item| item.path != path);
                }
                vec![reply.append1(Path::from("/"))]
            }
            (interface, member) => vec![error(
                "org.freedesktop.DBus.Error.UnknownMethod",
                &format!("the stand-in has no {interface}.{member}"),
            )],
        }
    }

    /// What to send for the prompts that the user has answered by now.
    fn answered_prompts(&mut self) -> Vec<Message> {
        let now = Instant::now();
        if let Some((_, reply, query)) = self.search.take_if(|(answer_at, ..)| *answer_at <= now) {
            if !self.dismiss_prompts {
                self.unlock();
            }
            let client = reply.destination().unwrap().to_string();
            let [open, locked] = self.search(&client, &query);
            return vec![reply.append2(open, locked)];
        }
        let (answered, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|(answer_at, ..)| *answer_at <= now);
        self.open = open;
        answered
            .into_iter()
            .map(|(_, path, request)| {
                let completed =
                    Message::new_signal(path, "org.freedesktop.Secret.Prompt", "Completed")
                        .unwrap();
                if self.dismiss_prompts {
                    return completed.append2(true, Variant(String::new()));
                }
                match request {
                    Request::Create(label, alias) => {
                        assert_eq!(alias, "default");
                        let collection = self.object_path("/org/freedesktop/secrets/collection");
                        self.default = Some(Collection {
                            path: collection.clone(),
                            label,
                            locked: false,
                            items: Vec::new(),
                        });
                        completed.append2(false, Variant(Path::from(collection)))
                    }
                    Request::Unlock(objects) => {
                        self.unlock();
                        completed.append2(false, Variant(objects))
                    }
                    Request::Access(client, items) => {
                        let answer = self.access.unwrap();
                        for item in &items {
                            let decision = answer(&self.item(item).attributes);
                            if decision != Access::LeftOut {
                                self.decisions
                                    .entry((client.clone(), item.to_string()))
                                    .or_insert(decision);
                            }
                        }
                        let (open, denied): (Vec<_>, Vec<_>) = items
                            .into_iter()
                            .partition(|item| self.allows(&client, item));
                        completed.append2(!denied.is_empty(), Variant(open))
                    }
                }
            })
            .collect()
    }
}

/// The string pairs of a dictionary inside a variant.
fn string_map(dictionary: &dyn RefArg) -> HashMap<String, String> {
    let mut entries = dictionary.as_iter().expect("a dictionary");
    let mut map = HashMap::new();
    while let (Some(key), Some(value)) = (entries.next(), entries.next()) {
        map.insert(
            key.as_str().unwrap().to_owned(),
            value.as_str().unwrap().to_owned(),
        );
    }
    map
}

/// Serves a [`Keyring`] as `org.freedesktop.secrets` until dropped.
struct Provider {
    keyring: Arc<Mutex<Keyring>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Provider {
    fn start(address: &str, keyring: Keyring) -> Self {
        let keyring = Arc::new(Mutex::new(keyring));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, started) = mpsc::channel();
        let thread = std::thread::spawn({
            let address = address.to_owned();
            let keyring = keyring.clone();
            let stop = stop.clone();
            move || {
                let mut channel = Channel::open_private(&address).unwrap();
                channel.register().unwrap();
                let request = Message::new_method_call(
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "RequestName",
                )
                .unwrap()
                // DBUS_NAME_FLAG_DO_NOT_QUEUE
                .append2("org.freedesktop.secrets", 4u32);
                let owner = channel
                    .send_with_reply_and_block(request, Duration::from_secs(5))
                    .unwrap();
                assert_eq!(owner.read1::<u32>().unwrap(), 1, "primary owner");
                ready.send(()).unwrap();
                while !stop.load(Ordering::Relaxed) {
                    let call = channel
                        .blocking_pop_message(Duration::from_millis(10))
                        .unwrap()
                        .filter(|message| message.msg_type() == MessageType::MethodCall);
                    let mut keyring = keyring.lock().unwrap();
                    let mut answers = call.map_or_else(Vec::new, |call| keyring.answer(&call));
                    answers.extend(keyring.answered_prompts());
                    drop(keyring);
                    for answer in answers {
                        channel.send(answer).unwrap();
                    }
                    channel.flush();
                }
            }
        });
        started.recv().expect("the stand-in provider started");
        Self {
            keyring,
            stop,
            thread: Some(thread),
        }
    }

    fn keyring(&self) -> MutexGuard<'_, Keyring> {
        self.keyring.lock().unwrap()
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn nothing_stored(result: Result<String, CoreError>) -> bool {
    matches!(result, Err(CoreError::Auth(message)) if message == "no stored credential")
}

/// Whether a call failed because the user left the keyring closed.
fn left_closed<T>(result: Result<T, CoreError>) -> bool {
    unavailable(&result, "the keyring prompt was dismissed")
        || unavailable(&result, "the keyring is locked")
}

fn not_shown<T>(result: Result<T, CoreError>) -> bool {
    unavailable(&result, "the keyring prompt could not be shown")
}

fn denied<T>(result: Result<T, CoreError>) -> bool {
    unavailable(&result, "the keyring denied access")
}

fn unavailable<T>(result: &Result<T, CoreError>, why: &str) -> bool {
    matches!(result, Err(CoreError::CredentialStoreUnavailable(reason)) if reason.starts_with(why))
}

/// libdbus reads the session bus address once per process, so this binary
/// has one test, which takes the scenarios in turn on one private bus.
#[test]
fn desktop_credentials_on_the_secret_service() {
    let Some(bus) = Bus::start() else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI needs dbus-daemon for this test"
        );
        eprintln!("skipped: dbus-daemon is not installed");
        return;
    };
    // The store connects to the session bus named here. This binary has no other
    // test reading the environment meanwhile.
    unsafe {
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &bus.address);
        std::env::remove_var("FLECTAR_MAIL_CREDENTIALS_INSECURE_FILE");
    }
    // The store waits as long as a prompt stays open. Fail instead of stalling
    // the run when one never completes; dropping the bus ends the stuck call.
    let (finished, outcome) = mpsc::channel();
    let scenarios = std::thread::spawn({
        let address = bus.address.clone();
        move || {
            // A new profile, with no provider on the bus at first.
            set_up_accounts(&address);
            keep_profiles_apart(&address);
            tell_a_locked_keyring(&address);
            leave_a_dismissed_prompt_away(&address);
            leave_a_keyring_unmade(&address);
            unlock_what_hides_its_items(&address);
            leave_another_open_keyring_be(&address);
            tell_a_late_answer_from_none(&address);
            ask_once_for_access(&address);
            ask_again_after_a_restart(&address);
            stop_waiting_for_a_provider_that_quit(&address);
            let _ = finished.send(());
        }
    });
    if let Err(mpsc::RecvTimeoutError::Timeout) = outcome.recv_timeout(Duration::from_secs(60)) {
        panic!("the credential store was still waiting after a minute");
    }
    if let Err(panic) = scenarios.join() {
        std::panic::resume_unwind(panic);
    }
}

/// A profile that has run before: its mail database exists.
fn profile_from_before(directory: &std::path::Path) -> Paths {
    let paths = Paths::for_tests(directory);
    std::fs::write(paths.db_file(), b"").unwrap();
    paths
}

/// Store `secret` the way every profile named its secrets before.
fn store_shared(user: &str, secret: &str) {
    keyring::Entry::new("flectar-mail", user)
        .unwrap()
        .set_password(secret)
        .unwrap();
}

fn shared_owner() -> String {
    keyring::Entry::new("flectar-mail", "profile")
        .unwrap()
        .get_password()
        .unwrap()
}

fn set_up_accounts(address: &str) {
    let profile = tempfile::tempdir().unwrap();
    let store = SystemCredentialStore::for_profile(&Paths::for_tests(profile.path()));

    let error = store.check_available().unwrap_err().to_string();
    assert!(
        error.starts_with(
            "secure credential storage is unavailable: no keyring service is running;"
        ),
        "{error}"
    );
    assert!(
        error.contains("(org.freedesktop.DBus.Error.ServiceUnknown: "),
        "{error}"
    );

    let provider = Provider::start(
        address,
        Keyring {
            dismiss_prompts: true,
            ..Keyring::default()
        },
    );
    let error = store.check_available().unwrap_err().to_string();
    assert_eq!(
        error,
        "secure credential storage is unavailable: the keyring prompt could not be shown; try \
         again, or unlock or create the keyring in your keyring manager"
    );
    assert_eq!(
        provider.keyring().created,
        [("Default keyring".to_owned(), "default".to_owned())]
    );
    // Reading or removing credentials finds nothing and creates no keyring, not
    // even in a profile from before.
    assert!(nothing_stored(store.load(7, Slot::Password)));
    store.delete_all(7).unwrap();
    let before = tempfile::tempdir().unwrap();
    let before = SystemCredentialStore::for_profile(&profile_from_before(before.path()));
    assert!(nothing_stored(before.load(7, Slot::Password)));
    assert_eq!(provider.keyring().created.len(), 1);
    assert!(provider.keyring().default.is_none());

    provider.keyring().dismiss_prompts = false;
    store.check_available().unwrap();
    store.store(7, Slot::Password, "hunter2").unwrap();
    assert_eq!(store.load(7, Slot::Password).unwrap(), "hunter2");
    {
        let keyring = provider.keyring();
        assert_eq!(keyring.created.len(), 2);
        let collection = keyring.default.as_ref().unwrap();
        assert_eq!(collection.label, "Default keyring");
        assert_eq!(collection.items.len(), 1, "the probe removed its entry");
    }

    store.store(7, Slot::Password, "correct horse").unwrap();
    assert_eq!(store.load(7, Slot::Password).unwrap(), "correct horse");
    store.delete_all(7).unwrap();
    assert!(nothing_stored(store.load(7, Slot::Password)));
    assert_eq!(
        provider.keyring().created.len(),
        2,
        "one keyring was created"
    );
}

fn keep_profiles_apart(address: &str) {
    let provider = Provider::start(address, Keyring::with_default_collection());
    store_shared("1:password", "native");
    store_shared("0:ai_api_key", "native key");

    // The first profile from before to start keeps its secrets where they are.
    let native = tempfile::tempdir().unwrap();
    let native_paths = profile_from_before(native.path());
    let native_store = SystemCredentialStore::for_profile(&native_paths);
    assert_eq!(native_store.load(1, Slot::Password).unwrap(), "native");
    assert_eq!(native_store.load(0, Slot::AiApiKey).unwrap(), "native key");

    // A second one from before can't tell its own from the first one's, so it
    // starts over under a service of its own.
    let flatpak = tempfile::tempdir().unwrap();
    let flatpak_store = SystemCredentialStore::for_profile(&profile_from_before(flatpak.path()));
    assert!(nothing_stored(flatpak_store.load(1, Slot::Password)));
    assert!(nothing_stored(flatpak_store.load(0, Slot::AiApiKey)));
    assert_eq!(shared_owner(), "contested");

    // Storing and removing no longer reach the other profile's secrets.
    flatpak_store.store(1, Slot::Password, "flatpak").unwrap();
    assert_eq!(flatpak_store.load(1, Slot::Password).unwrap(), "flatpak");
    assert_eq!(native_store.load(1, Slot::Password).unwrap(), "native");
    native_store
        .store(1, Slot::Password, "native again")
        .unwrap();
    assert_eq!(flatpak_store.load(1, Slot::Password).unwrap(), "flatpak");
    flatpak_store.delete_all(1).unwrap();
    assert!(nothing_stored(flatpak_store.load(1, Slot::Password)));
    assert_eq!(
        native_store.load(1, Slot::Password).unwrap(),
        "native again"
    );

    // Its secrets may be the second one's, so the first one starts over too
    // when it next starts.
    let restarted = SystemCredentialStore::for_profile(&native_paths);
    assert!(nothing_stored(restarted.load(1, Slot::Password)));
    restarted.store(1, Slot::Password, "native, own").unwrap();
    assert_eq!(restarted.load(1, Slot::Password).unwrap(), "native, own");

    // A new profile has a service of its own from the start.
    let new = tempfile::tempdir().unwrap();
    let new_store = SystemCredentialStore::for_profile(&Paths::for_tests(new.path()));
    assert!(nothing_stored(new_store.load(1, Slot::Password)));
    new_store.store(1, Slot::Password, "new").unwrap();
    assert_eq!(new_store.load(1, Slot::Password).unwrap(), "new");
    assert_eq!(restarted.load(1, Slot::Password).unwrap(), "native, own");
    assert_eq!(shared_owner(), "contested");
    drop(provider);

    // The only profile from before keeps its secrets across starts.
    let _provider = Provider::start(address, Keyring::with_default_collection());
    store_shared("1:password", "only");
    let only = tempfile::tempdir().unwrap();
    let only_paths = profile_from_before(only.path());
    assert_eq!(
        SystemCredentialStore::for_profile(&only_paths)
            .load(1, Slot::Password)
            .unwrap(),
        "only"
    );
    let owner = shared_owner();
    assert_ne!(owner, "contested");
    let next_start = SystemCredentialStore::for_profile(&only_paths);
    assert_eq!(next_start.load(1, Slot::Password).unwrap(), "only");
    next_start
        .store(1, Slot::Password, "only, changed")
        .unwrap();
    assert_eq!(next_start.load(1, Slot::Password).unwrap(), "only, changed");
    assert_eq!(shared_owner(), owner);

    // Starting only reads the claim: a keyring that lost it keeps the profile's
    // secrets and isn't written to.
    let claim = keyring::Entry::new("flectar-mail", "profile").unwrap();
    claim.delete_credential().unwrap();
    let after_reset = SystemCredentialStore::for_profile(&only_paths);
    assert_eq!(
        after_reset.load(1, Slot::Password).unwrap(),
        "only, changed"
    );
    assert!(matches!(claim.get_password(), Err(keyring::Error::NoEntry)));
}

fn tell_a_locked_keyring(address: &str) {
    let locked = SystemCredentialStore::default_keyring_locked;
    let error = locked().unwrap_err().to_string();
    assert!(
        error.starts_with(
            "secure credential storage is unavailable: no keyring service is running;"
        ),
        "{error}"
    );

    let provider = Provider::start(address, Keyring::default());
    assert!(!locked().unwrap(), "there is no default keyring");
    provider.keyring().default = Keyring::with_default_collection().default;
    assert!(!locked().unwrap(), "the default keyring is open");
    provider.keyring().default.as_mut().unwrap().locked = true;
    assert!(locked().unwrap(), "the default keyring is locked");
    assert!(provider.keyring().created.is_empty());
}

/// The accounts retry by themselves for as long as their credentials can't be
/// read, and must not bring a dismissed prompt back (#1349).
fn leave_a_dismissed_prompt_away(address: &str) {
    let profile = tempfile::tempdir().unwrap();
    let store = Arc::new(SystemCredentialStore::for_profile(&Paths::for_tests(
        profile.path(),
    )));
    let provider = Provider::start(address, Keyring::with_default_collection());
    for account in 1..=3 {
        store.store(account, Slot::Password, "hunter2").unwrap();
    }
    {
        let mut keyring = provider.keyring();
        keyring.lock();
        keyring.dismiss_prompts = true;
        keyring.answer_after = A_MOMENT;
    }

    // At a start every account reads its credentials at once.
    let accounts: Vec<_> = (1..=3)
        .map(|account| {
            let store = store.clone();
            std::thread::spawn(move || store.load(account, Slot::Password))
        })
        .collect();
    for account in accounts {
        assert!(left_closed(account.join().unwrap()));
    }
    assert_eq!(provider.keyring().prompts_seen(), 1);

    // Nothing the app does by itself brings it back.
    assert!(left_closed(store.load(1, Slot::Password)));
    assert!(left_closed(store.store(1, Slot::Password, "changed")));
    assert!(left_closed(store.store(4, Slot::Password, "new")));
    assert!(left_closed(store.delete(1, Slot::Password)));
    assert!(left_closed(store.delete_all(1)));
    // What needs no prompt still works.
    assert!(nothing_stored(store.load(4, Slot::Password)));
    store.delete_all(4).unwrap();
    assert_eq!(provider.keyring().prompts_seen(), 0);

    // The user asks for something that needs it, and dismisses it again. This
    // time the call stores something new.
    store.ask_again();
    assert!(left_closed(store.store(4, Slot::Password, "new")));
    assert!(left_closed(store.store(4, Slot::Password, "new")));
    assert!(left_closed(store.load(1, Slot::Password)));
    assert_eq!(provider.keyring().prompts_seen(), 1);

    // They open the keyring in another app, and close it again.
    provider.keyring().unlock();
    assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
    provider.keyring().lock();
    assert!(left_closed(store.load(1, Slot::Password)));
    assert_eq!(provider.keyring().prompts_seen(), 0);

    // They ask once more and unlock it.
    provider.keyring().dismiss_prompts = false;
    store.ask_again();
    assert_eq!(store.load(2, Slot::Password).unwrap(), "hunter2");
    assert_eq!(store.load(3, Slot::Password).unwrap(), "hunter2");
    assert_eq!(provider.keyring().prompts_seen(), 1);

    // Nobody is that quick: the desktop couldn't show the prompt, as while a
    // login is still starting, so the next try asks again. The keyring may be
    // slow to start then too.
    {
        let mut keyring = provider.keyring();
        keyring.lock();
        keyring.dismiss_prompts = true;
        keyring.answer_after = Duration::ZERO;
        keyring.slow_on = Some("ReadAlias");
    }
    store.ask_again();
    assert!(not_shown(store.load(1, Slot::Password)));
    assert!(not_shown(store.load(1, Slot::Password)));
    assert_eq!(provider.keyring().prompts_seen(), 2);
}

/// The prompt for the first keyring's password stays away too.
fn leave_a_keyring_unmade(address: &str) {
    let profile = tempfile::tempdir().unwrap();
    let store = SystemCredentialStore::for_profile(&Paths::for_tests(profile.path()));
    let provider = Provider::start(
        address,
        Keyring {
            dismiss_prompts: true,
            answer_after: A_MOMENT,
            ..Keyring::default()
        },
    );
    assert!(left_closed(store.store(1, Slot::Password, "hunter2")));
    assert!(left_closed(store.store(1, Slot::Password, "hunter2")));
    assert!(nothing_stored(store.load(1, Slot::Password)));
    assert_eq!(provider.keyring().prompts_seen(), 1);

    // Signing in asks again.
    provider.keyring().dismiss_prompts = false;
    store.check_available().unwrap();
    store.store(1, Slot::Password, "hunter2").unwrap();
    assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
    assert_eq!(provider.keyring().prompts_seen(), 1);
}

/// KeePassXC and oo7 find nothing in a locked keyring. That's no missing
/// password, which would have the account sign in again (#1426).
fn unlock_what_hides_its_items(address: &str) {
    for (hides, other) in [
        (Hides::Everything { search_asks: true }, None),
        (Hides::Everything { search_asks: false }, None),
        (Hides::Attributes, Some(Collection::new("session"))),
    ] {
        let provider = Provider::start(
            address,
            Keyring {
                hides: Some(hides),
                other,
                answer_after: A_MOMENT,
                ..Keyring::with_default_collection()
            },
        );
        store_shared("1:password", "hunter2");
        store_shared("2:password", "correct horse");
        let profile = tempfile::tempdir().unwrap();
        let paths = profile_from_before(profile.path());
        let before = SystemCredentialStore::for_profile(&paths);
        assert_eq!(before.load(1, Slot::Password).unwrap(), "hunter2");
        assert_eq!(provider.keyring().prompts_seen(), 0);

        // The app starts while it's locked, and the user dismisses the prompt.
        let store = Arc::new(SystemCredentialStore::for_profile(&paths));
        provider.keyring().lock();
        provider.keyring().dismiss_prompts = true;
        let accounts: Vec<_> = (1..=3)
            .map(|account| {
                let store = store.clone();
                std::thread::spawn(move || store.load(account, Slot::Password))
            })
            .collect();
        for account in accounts {
            assert!(left_closed(account.join().unwrap()));
        }
        assert!(left_closed(store.store(1, Slot::Password, "changed")));
        assert!(left_closed(store.delete(1, Slot::Password)));
        assert_eq!(provider.keyring().prompts_seen(), 1);

        // They ask again and unlock it.
        provider.keyring().dismiss_prompts = false;
        store.ask_again();
        assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
        assert_eq!(store.load(2, Slot::Password).unwrap(), "correct horse");
        assert!(nothing_stored(store.load(3, Slot::Password)));
        assert_eq!(provider.keyring().prompts_seen(), 1);

        // Another profile can't take a claim that it doesn't see.
        provider.keyring().lock();
        let second = tempfile::tempdir().unwrap();
        let second = SystemCredentialStore::for_profile(&profile_from_before(second.path()));
        assert!(nothing_stored(second.load(1, Slot::Password)));
        assert_eq!(provider.keyring().prompts_seen(), 1);
        assert_eq!(shared_owner(), "contested");
    }
}

/// An item in an open keyring needs no other one unlocked, and KeePassXC's
/// users may leave a database locked on purpose.
fn leave_another_open_keyring_be(address: &str) {
    for hides in [Hides::Everything { search_asks: true }, Hides::Attributes] {
        let profile = tempfile::tempdir().unwrap();
        let store = SystemCredentialStore::for_profile(&Paths::for_tests(profile.path()));
        let provider = Provider::start(
            address,
            Keyring {
                hides: Some(hides),
                dismiss_prompts: true,
                answer_after: A_MOMENT,
                ..Keyring::with_default_collection()
            },
        );
        store.store(1, Slot::Password, "hunter2").unwrap();
        {
            let mut keyring = provider.keyring();
            let mut item = keyring.default.as_mut().unwrap().items.remove(0);
            item.path = "/org/freedesktop/secrets/collection/session/1".into();
            keyring.other.as_mut().unwrap().items.push(item);
            let other = keyring.object_path("/org/freedesktop/secrets/collection/login");
            keyring.default.as_mut().unwrap().items.push(Item {
                path: other,
                attributes: HashMap::from([("application".into(), "other".into())]),
                secret: Vec::new(),
            });
            keyring.lock();
        }
        assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
        assert_eq!(provider.keyring().prompts_seen(), 0);
        if hides != Hides::Attributes {
            assert!(nothing_stored(store.load(2, Slot::Password)));
            assert_eq!(provider.keyring().prompts_seen(), 0);
        }
    }
}

/// A provider that hides things may still be starting and not answer in time.
/// That doesn't make the password a missing one either.
fn tell_a_late_answer_from_none(address: &str) {
    let profile = tempfile::tempdir().unwrap();
    let store = SystemCredentialStore::for_profile(&Paths::for_tests(profile.path()));
    let provider = Provider::start(
        address,
        Keyring {
            hides: Some(Hides::Attributes),
            ..Keyring::with_default_collection()
        },
    );
    store.store(1, Slot::Password, "hunter2").unwrap();
    for late in ["ReadAlias", "Get"] {
        provider.keyring().lock();
        provider.keyring().silent_on = Some(late);
        let error = store.load(1, Slot::Password).unwrap_err().to_string();
        assert!(
            error.contains("(org.freedesktop.DBus.Error.NoReply: "),
            "{late}: {error}"
        );
        assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
    }
}

/// KeePassXC asks whether the app may use an entry, and remembers the answer
/// until the app's connection to the bus closes (#1434).
fn ask_once_for_access(address: &str) {
    let profile = tempfile::tempdir().unwrap();
    let store = Arc::new(SystemCredentialStore::for_profile(&Paths::for_tests(
        profile.path(),
    )));
    let provider = Provider::start(
        address,
        Keyring {
            access: Some(|_| Access::Allowed),
            answer_after: A_MOMENT,
            ..Keyring::with_default_collection()
        },
    );
    // It doesn't ask about an entry that the app has just made.
    for account in 1..=3 {
        store.store(account, Slot::Password, "hunter2").unwrap();
        assert_eq!(store.load(account, Slot::Password).unwrap(), "hunter2");
    }
    assert_eq!(provider.keyring().prompts_seen(), 0);
    let next_start = || {
        provider.keyring().decisions.clear();
        store.ask_again();
    };

    // One question covers them all, however often the accounts use them.
    next_start();
    let accounts: Vec<_> = (1..=3)
        .map(|account| {
            let store = store.clone();
            std::thread::spawn(move || store.load(account, Slot::Password))
        })
        .collect();
    for account in accounts {
        assert_eq!(account.join().unwrap().unwrap(), "hunter2");
    }
    store.store(1, Slot::Password, "correct horse").unwrap();
    assert_eq!(store.load(1, Slot::Password).unwrap(), "correct horse");
    assert!(nothing_stored(store.load(4, Slot::Password)));
    assert_eq!(provider.keyring().prompts_seen(), 1);

    // The user can have it ask before every use.
    next_start();
    provider.keyring().access = Some(|_| Access::AllowedOnce);
    for _ in 0..2 {
        assert_eq!(store.load(2, Slot::Password).unwrap(), "hunter2");
        assert_eq!(provider.keyring().prompts_seen(), 1);
    }

    // They leave one entry out, and aren't asked about it until they need it.
    next_start();
    provider.keyring().access = Some(|item| match item["username"].as_str() {
        "2:password" => Access::LeftOut,
        _ => Access::Allowed,
    });
    assert_eq!(store.load(1, Slot::Password).unwrap(), "correct horse");
    assert!(denied(store.load(2, Slot::Password)));
    assert!(denied(store.store(2, Slot::Password, "changed")));
    assert_eq!(store.load(3, Slot::Password).unwrap(), "hunter2");
    assert_eq!(provider.keyring().prompts_seen(), 1);
    provider.keyring().access = Some(|_| Access::Allowed);
    store.ask_again();
    assert_eq!(store.load(2, Slot::Password).unwrap(), "hunter2");
    assert_eq!(provider.keyring().prompts_seen(), 1);

    // They deny them all, which only KeePassXC can take back. The app may still
    // remove one.
    next_start();
    provider.keyring().access = Some(|_| Access::Denied);
    for account in 1..=3 {
        assert!(denied(store.load(account, Slot::Password)));
        store.ask_again();
    }
    store.delete(2, Slot::Password).unwrap();
    assert!(nothing_stored(store.load(2, Slot::Password)));
    assert_eq!(provider.keyring().prompts_seen(), 1);

    // They close the question. It comes back once they need an entry.
    next_start();
    provider.keyring().access = Some(|_| Access::Allowed);
    provider.keyring().dismiss_prompts = true;
    assert!(denied(store.load(1, Slot::Password)));
    assert!(denied(store.load(3, Slot::Password)));
    assert_eq!(provider.keyring().prompts_seen(), 1);
    provider.keyring().dismiss_prompts = false;
    store.ask_again();
    assert_eq!(store.load(1, Slot::Password).unwrap(), "correct horse");
    assert_eq!(store.load(3, Slot::Password).unwrap(), "hunter2");
    assert_eq!(provider.keyring().prompts_seen(), 1);
    assert!(provider.keyring().sessions.is_empty(), "all were closed");
}

/// The keyring's program may restart while the app runs.
fn ask_again_after_a_restart(address: &str) {
    let profile = tempfile::tempdir().unwrap();
    let store = SystemCredentialStore::for_profile(&Paths::for_tests(profile.path()));
    let mut keyring = Keyring {
        access: Some(|_| Access::Allowed),
        ..Keyring::with_default_collection()
    };
    for start in 0..3 {
        let provider = Provider::start(address, keyring);
        if start == 0 {
            store.store(1, Slot::Password, "hunter2").unwrap();
        }
        assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
        assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
        assert_eq!(provider.keyring().prompts_seen(), start.min(1));
        keyring = std::mem::take(&mut *provider.keyring());
        keyring.decisions.clear();
        keyring.sessions.clear();
    }
}

/// It may also quit while its prompt is open, which then never completes.
fn stop_waiting_for_a_provider_that_quit(address: &str) {
    let profile = tempfile::tempdir().unwrap();
    let store = Arc::new(SystemCredentialStore::for_profile(&Paths::for_tests(
        profile.path(),
    )));
    let provider = Provider::start(address, Keyring::with_default_collection());
    store.store(1, Slot::Password, "hunter2").unwrap();
    provider.keyring().lock();
    provider.keyring().answer_after = Duration::from_secs(3600);
    let load = std::thread::spawn({
        let store = store.clone();
        move || store.load(1, Slot::Password)
    });
    while provider.keyring().prompts_seen() == 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(A_MOMENT);
    let mut keyring = std::mem::take(&mut *provider.keyring());
    drop(provider);
    assert!(left_closed(load.join().unwrap()));

    keyring.open.clear();
    keyring.unlock();
    let _provider = Provider::start(address, keyring);
    assert_eq!(store.load(1, Slot::Password).unwrap(), "hunter2");
}
