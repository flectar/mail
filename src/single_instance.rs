//! One desktop process per profile.
//!
//! The process that locks `instance.lock` in the profile's data directory owns
//! the profile and listens on a private local endpoint: a Unix socket, or on
//! Windows a named pipe only this user can open. A later launch asks that
//! process to show its window, passing on any mail links it was opened with,
//! and exits. So opening Flectar Mail from a launcher or a `mailto:` link while
//! it runs in the background uses the existing window instead of starting a second
//! sync engine on the same database. A sign-in launch that finds the
//! application already running exits without disturbing it.
//!
//! Other users can't lock a file in this user's data directory, so they can't
//! keep a launch from owning the profile. Pipe names are shared by every user
//! of the computer, so on Windows the owner listens under a new random name
//! each run, and a later launch talks only to this user's process in this
//! session.
//!
//! Both the lock and the endpoint are released by the kernel when the owner
//! exits, even after a crash, so a stale endpoint never blocks a later launch.

use crate::mailto_links::{MAX_LAUNCH_LINKS, is_link};
use flectar_mail_core::mailto;
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, TryLockError},
    io,
    path::Path,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::Duration,
};
use tokio::{io::AsyncReadExt, runtime::Handle, task::JoinHandle};

/// The only request: show and focus the main window. The first line may add
/// the launcher's activation token so the compositor lets the window take
/// focus; each further line is a mail link to open.
const SHOW: &str = "show";
/// Activation tokens are short opaque strings; bound what we accept.
const MAX_TOKEN: usize = 512;
/// Marks a percent-encoded token: startup notification puts the app's name
/// and the computer's into it, with spaces and letters outside ASCII. An
/// older version that is still running, as after an update, refuses a request
/// with those, but shows its window for this form. No escape starts with it.
const ENCODED: &str = "%:";
const ESCAPED: &AsciiSet = &CONTROLS.add(b' ').add(b'%');
/// Longer than any valid request, so a misbehaving client cannot make the
/// owner buffer more.
const MAX_REQUEST: u64 =
    (SHOW.len() + 1 + MAX_TOKEN + 1 + MAX_LAUNCH_LINKS * (mailto::MAX_URI_BYTES + 1)) as u64;
/// How long the owner waits for a connected client to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a later launch waits for a starting owner to accept requests.
const CONNECT_ATTEMPTS: u32 = 40;
const CONNECT_RETRY: Duration = Duration::from_millis(50);

pub(crate) enum Acquired {
    /// This process owns the profile. Keep the value alive until exit.
    Primary(Primary),
    /// Another process owns the profile and received the request.
    Forwarded,
    /// Another process owns the profile but could not be reached. Starting a
    /// second sync engine on the same database would be worse than exiting.
    Unresponsive(io::Error),
}

/// What a launch should ask of an already running instance.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Request {
    /// Show the window and open the mail links.
    Show(Activation),
    /// A sign-in launch: leave a running instance exactly as it is.
    Nothing,
}

/// A launch handed to the running instance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Activation {
    /// The launcher's token, for the compositor to let the window take focus.
    pub(crate) activation_token: Option<String>,
    /// `mailto:` and `mid:` links the launch was opened with.
    pub(crate) links: Vec<String>,
}

/// The launches handed to this process. It takes them from when it owns the
/// profile, before the graphics driver is first called: a launch that nobody
/// took would be gone when another process replaces this one.
#[derive(Default)]
pub(crate) struct Launches(Mutex<Taken>);

enum Taken {
    /// No window exists yet, and these wait for it.
    Early(Vec<Activation>),
    /// Gives each to the window.
    Window(Box<dyn Fn(Activation) + Send>),
}

impl Default for Taken {
    fn default() -> Self {
        Self::Early(Vec::new())
    }
}

impl Launches {
    /// A launch came in, on any thread.
    pub(crate) fn take(&self, activation: Activation) {
        // Kept from here: the UI thread may be stuck in the graphics driver,
        // and then never gets to it before the app is replaced.
        crate::mailto_links::note(&activation.links);
        crate::window_chrome::launched_again(activation.activation_token.clone());
        match &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Taken::Early(early) => early.push(activation),
            Taken::Window(open) => open(activation),
        }
    }

    /// The window exists: `open` gets the launches that waited for it, and
    /// each later one. It must only forward to the UI thread.
    pub(crate) fn window_exists(&self, open: impl Fn(Activation) + Send + 'static) {
        let mut taken = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Taken::Early(early) = &mut *taken {
            std::mem::take(early).into_iter().for_each(&open);
        }
        *taken = Taken::Window(Box::new(open));
    }
}

/// Runs on a runtime worker thread with each forwarded launch.
type ShowCallback = Arc<dyn Fn(Activation) + Send + Sync>;

pub(crate) struct Primary {
    endpoint: imp::Endpoint,
    server: Option<(Handle, JoinHandle<()>)>,
}

impl Primary {
    /// Start answering later launches. `show` receives each forwarded
    /// launch on a runtime worker thread and must forward to the UI thread
    /// itself.
    pub(crate) fn serve(
        &mut self,
        runtime: &Handle,
        show: impl Fn(Activation) + Send + Sync + 'static,
    ) {
        let show: ShowCallback = Arc::new(show);
        let _context = runtime.enter();
        if let Some(task) = self.endpoint.serve(show) {
            self.server = Some((runtime.clone(), task));
        }
    }

    /// A profile lock alone does not let a later launch show the window.
    /// For example, a Unix socket path may be too long to bind.
    pub(crate) fn can_reopen(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(|(_, task)| !task.is_finished())
    }
}

impl Drop for Primary {
    fn drop(&mut self) {
        // Close the endpoint before returning, so a process started right
        // after this one exits (the CPU fallback restart) can take it over.
        if let Some((runtime, task)) = self.server.take() {
            task.abort();
            let _ = runtime.block_on(task);
        }
    }
}

/// Claim the profile in `data_dir`, or hand `request` to the process that
/// already owns it.
pub(crate) fn acquire(runtime: &Handle, data_dir: &Path, request: Request) -> io::Result<Acquired> {
    std::fs::create_dir_all(data_dir)?;
    let _context = runtime.enter();
    let mut retried = false;
    loop {
        if let Some(endpoint) = imp::claim(data_dir)? {
            return Ok(Acquired::Primary(Primary {
                endpoint,
                server: None,
            }));
        }
        let Request::Show(activation) = &request else {
            return Ok(Acquired::Forwarded);
        };
        let message = encode_show(activation);
        match runtime.block_on(imp::forward(data_dir, &message)) {
            Ok(()) => return Ok(Acquired::Forwarded),
            // The owner may have exited after the claim failed; claim again.
            Err(_) if !retried => retried = true,
            Err(error) => return Ok(Acquired::Unresponsive(error)),
        }
    }
}

/// A short, stable name for the profile; endpoints share a namespace across
/// profiles and, for named pipes, across users.
pub(crate) fn profile_key(data_dir: &Path) -> String {
    let digest = Sha256::digest(data_dir.as_os_str().as_encoded_bytes());
    hex(&digest[..12])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The owner's lock on the profile, for `release` to give up.
static OWNED: Mutex<Weak<File>> = Mutex::new(Weak::new());

/// Lock the profile for this process, or `None` while another process holds
/// the lock. The kernel drops it when the process exits.
fn lock(data_dir: &Path) -> io::Result<Option<Arc<File>>> {
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join("instance.lock"))?;
    match lock.try_lock() {
        Ok(()) => {
            let lock = Arc::new(lock);
            *OWNED.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&lock);
            Ok(Some(lock))
        }
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Give the profile up while its owner still runs, so the process started
/// next can own it. Only a process that is about to be replaced without
/// being able to end in order does this: one whose UI thread is stuck in the
/// graphics driver (`gpu_start`).
pub(crate) fn release() {
    let lock = OWNED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .upgrade();
    if let Some(lock) = lock {
        unlock(&lock);
    }
}

fn unlock(lock: &File) {
    if let Err(error) = lock.unlock() {
        eprintln!("could not release the profile: {error}");
    }
}

async fn read_request(stream: impl tokio::io::AsyncRead + Unpin) -> Option<Vec<u8>> {
    let mut request = Vec::new();
    let mut stream = stream.take(MAX_REQUEST);
    tokio::time::timeout(REQUEST_TIMEOUT, stream.read_to_end(&mut request))
        .await
        .ok()?
        .ok()?;
    Some(request)
}

/// Whether a request can hold `token` as it is.
fn valid_token(token: &str) -> bool {
    (1..=MAX_TOKEN).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The launcher's token as a request holds it. None for one that is too long
/// or has control characters, which goes without rather than failing the
/// launch.
fn encode_token(token: &str) -> Option<String> {
    if token.chars().any(char::is_control) {
        return None;
    }
    let encoded = if valid_token(token) && !token.starts_with(ENCODED) {
        token.to_owned()
    } else {
        format!("{ENCODED}{}", utf8_percent_encode(token, ESCAPED))
    };
    (!token.is_empty() && valid_token(&encoded)).then_some(encoded)
}

/// The launcher's token again, exactly as it was.
fn decode_token(token: &str) -> Option<String> {
    if !valid_token(token) {
        return None;
    }
    let Some(encoded) = token.strip_prefix(ENCODED) else {
        return Some(token.to_owned());
    };
    let token = percent_decode_str(encoded).decode_utf8().ok()?;
    (!token.is_empty() && !token.chars().any(char::is_control)).then(|| token.into_owned())
}

fn encode_show(activation: &Activation) -> Vec<u8> {
    let mut request = match activation
        .activation_token
        .as_deref()
        .and_then(encode_token)
    {
        Some(token) => format!("{SHOW} {token}\n"),
        None => format!("{SHOW}\n"),
    };
    // Line breaks mean the same percent-encoded inside a mailto link, so a
    // link always fits on one line. Links the owner would refuse are dropped
    // here rather than failing the whole launch.
    let links = activation
        .links
        .iter()
        .map(|link| link.replace('\r', "%0D").replace('\n', "%0A"))
        .filter(|link| valid_link(link))
        .take(MAX_LAUNCH_LINKS);
    for link in links {
        request.push_str(&link);
        request.push('\n');
    }
    request.into_bytes()
}

/// The launch for a well-formed show request; anything else is ignored.
fn parse_show(request: &[u8]) -> Option<Activation> {
    let request = std::str::from_utf8(request).ok()?.strip_suffix('\n')?;
    let mut lines = request.split('\n');
    let first = lines.next()?;
    let activation_token = match first.split_once(' ') {
        None if first == SHOW => None,
        Some((SHOW, token)) => Some(decode_token(token)?),
        _ => return None,
    };
    let links = lines.map(str::to_owned).collect::<Vec<_>>();
    if links.len() > MAX_LAUNCH_LINKS || !links.iter().all(|link| valid_link(link)) {
        return None;
    }
    Some(Activation {
        activation_token,
        links,
    })
}

fn valid_link(link: &str) -> bool {
    is_link(link) && link.len() <= mailto::MAX_URI_BYTES && !link.contains(['\r', '\n'])
}

fn handle_request(request: Option<Vec<u8>>, show: &(dyn Fn(Activation) + Send + Sync)) {
    if let Some(activation) = request.as_deref().and_then(parse_show) {
        show(activation);
    }
}

#[cfg(unix)]
mod imp {
    use super::{
        CONNECT_ATTEMPTS, CONNECT_RETRY, ShowCallback, handle_request, lock, profile_key,
        read_request,
    };
    use std::{
        fs::File,
        io,
        os::unix::{fs::MetadataExt, net::UnixListener},
        path::{Path, PathBuf},
        sync::Arc,
    };
    use tokio::{io::AsyncWriteExt, task::JoinHandle};

    /// `sockaddr_un` holds 104 bytes on macOS and 108 on Linux, including
    /// the terminator.
    const MAX_SOCKET_PATH: usize = 103;

    pub(super) struct Endpoint {
        /// Held for the life of the process; the kernel drops the lock when
        /// the process exits.
        _lock: Arc<File>,
        listener: Option<UnixListener>,
        /// The bound socket file and its device and inode numbers.
        socket: Option<(PathBuf, (u64, u64))>,
    }

    impl Endpoint {
        pub(super) fn serve(&mut self, show: ShowCallback) -> Option<JoinHandle<()>> {
            let listener = match tokio::net::UnixListener::from_std(self.listener.take()?) {
                Ok(listener) => listener,
                Err(error) => {
                    eprintln!("could not accept launch requests: {error}");
                    return None;
                }
            };
            Some(tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        continue;
                    };
                    let show = Arc::clone(&show);
                    tokio::spawn(async move {
                        handle_request(read_request(stream).await, show.as_ref());
                    });
                }
            }))
        }
    }

    impl Drop for Endpoint {
        fn drop(&mut self) {
            // Remove only the socket this process bound. The lock is still
            // held here, so no other process can have replaced it yet.
            if let Some((path, identity)) = self.socket.take()
                && std::fs::symlink_metadata(&path)
                    .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == identity)
            {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Prefer the per-user runtime directory: it is private, cleared at
    /// logout and short enough for socket paths.
    fn socket_path(data_dir: &Path) -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute() && directory.is_dir())
            .map(|directory| {
                directory.join(format!("com.flectar.mail-{}.sock", profile_key(data_dir)))
            })
            .unwrap_or_else(|| data_dir.join("instance.sock"))
    }

    pub(super) fn claim(data_dir: &Path) -> io::Result<Option<Endpoint>> {
        let Some(lock) = lock(data_dir)? else {
            return Ok(None);
        };

        let mut endpoint = Endpoint {
            _lock: lock,
            listener: None,
            socket: None,
        };
        let path = socket_path(data_dir);
        if path.as_os_str().len() > MAX_SOCKET_PATH {
            eprintln!(
                "{} is too long for a socket; later launches cannot show this window",
                path.display()
            );
            return Ok(Some(endpoint));
        }
        // Holding the lock proves any existing socket is stale.
        match std::fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let metadata = std::fs::symlink_metadata(&path)?;
        endpoint.socket = Some((path, (metadata.dev(), metadata.ino())));
        endpoint.listener = Some(listener);
        Ok(Some(endpoint))
    }

    pub(super) async fn forward(data_dir: &Path, request: &[u8]) -> io::Result<()> {
        let path = socket_path(data_dir);
        let mut attempt = 0;
        // The owner takes the lock just before binding; give a starting
        // owner a moment to begin listening.
        let mut stream = loop {
            match tokio::net::UnixStream::connect(&path).await {
                Ok(stream) => break stream,
                Err(error) if attempt + 1 < CONNECT_ATTEMPTS => {
                    if !matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) {
                        return Err(error);
                    }
                    attempt += 1;
                    tokio::time::sleep(CONNECT_RETRY).await;
                }
                Err(error) => return Err(error),
            }
        };
        stream.write_all(request).await?;
        stream.shutdown().await
    }
}

#[cfg(windows)]
mod imp {
    use super::{
        CONNECT_ATTEMPTS, CONNECT_RETRY, ShowCallback, handle_request, hex, lock, profile_key,
        read_request,
    };
    use crate::platform::windows_security::{CurrentUserOnly, Peer, pipe_server};
    use std::{fs::File, io, path::Path, sync::Arc};
    use tokio::{
        io::AsyncWriteExt,
        net::windows::named_pipe::{
            ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
        },
        task::JoinHandle,
    };
    use windows_sys::Win32::{
        Foundation::ERROR_PIPE_BUSY, Security::Cryptography::ProcessPrng,
        UI::WindowsAndMessaging::AllowSetForegroundWindow,
    };

    /// Where the owner keeps the name of the pipe it listens on.
    const PIPE_FILE: &str = "instance.pipe";
    /// The random part of a pipe's name.
    const NONCE_BYTES: usize = 16;

    pub(super) struct Endpoint {
        name: String,
        security: Arc<CurrentUserOnly>,
        server: Option<NamedPipeServer>,
        /// Held for the life of the process; the kernel drops the lock when
        /// the process exits.
        _lock: Arc<File>,
    }

    impl Endpoint {
        pub(super) fn serve(&mut self, show: ShowCallback) -> Option<JoinHandle<()>> {
            let mut server = self.server.take()?;
            let name = self.name.clone();
            let security = Arc::clone(&self.security);
            Some(tokio::spawn(async move {
                loop {
                    if server.connect().await.is_err() {
                        // The client went away before it was accepted.
                        server = match pipe(&name, &security, false) {
                            Ok(server) => server,
                            Err(_) => return,
                        };
                        continue;
                    }
                    // Create the next instance before handing this one off, so
                    // the pipe name never disappears while this process runs.
                    let connected = match pipe(&name, &security, false) {
                        Ok(next) => std::mem::replace(&mut server, next),
                        Err(_) => return,
                    };
                    let show = Arc::clone(&show);
                    tokio::spawn(async move {
                        handle_request(read_request(connected).await, show.as_ref());
                    });
                }
            }))
        }
    }

    /// Anyone may create a pipe under a name no one holds, so a name another
    /// user knew in advance would let them take this user's launches. Each
    /// owner listens under a new random name, kept in the data directory.
    fn pipe_name(data_dir: &Path, nonce: &str) -> String {
        format!(
            r"\\.\pipe\com.flectar.mail-{}-{nonce}",
            profile_key(data_dir)
        )
    }

    fn new_nonce() -> String {
        let mut bytes = [0u8; NONCE_BYTES];
        // SAFETY: `bytes` holds the `NONCE_BYTES` the call writes. It always
        // succeeds.
        unsafe { ProcessPrng(bytes.as_mut_ptr(), bytes.len()) };
        hex(&bytes)
    }

    /// Only this user can open the pipe. The default security descriptor
    /// would let every user, and anonymous clients, open it for reading.
    /// Clients open it both ways, like the agents' pipe, whose clients ask it
    /// who serves it in the same way.
    fn pipe(name: &str, security: &CurrentUserOnly, first: bool) -> io::Result<NamedPipeServer> {
        let mut attributes = security.attributes();
        // SAFETY: `attributes` points at a security descriptor that `security`
        // keeps alive for this call.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, (&raw mut attributes).cast())
        }
    }

    pub(super) fn claim(data_dir: &Path) -> io::Result<Option<Endpoint>> {
        let Some(lock) = lock(data_dir)? else {
            return Ok(None);
        };
        let nonce = new_nonce();
        let name = pipe_name(data_dir, &nonce);
        let security = Arc::new(CurrentUserOnly::new()?);
        let server = pipe(&name, &security, true)?;
        // Only once the pipe exists, so the name leads to this process.
        std::fs::write(data_dir.join(PIPE_FILE), &nonce)?;
        Ok(Some(Endpoint {
            name,
            security,
            server: Some(server),
            _lock: lock,
        }))
    }

    pub(super) async fn forward(data_dir: &Path, request: &[u8]) -> io::Result<()> {
        let mut attempt = 0;
        // The owner names its pipe just after taking the lock; give a
        // starting owner a moment.
        let (mut client, owner) = loop {
            match connect(data_dir) {
                Ok(connected) => break connected,
                Err(error)
                    if attempt + 1 < CONNECT_ATTEMPTS
                        && (error.kind() == io::ErrorKind::NotFound
                            || error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)) =>
                {
                    attempt += 1;
                    tokio::time::sleep(CONNECT_RETRY).await;
                }
                Err(error) => return Err(error),
            }
        };
        // This launch was started by the user and may bring a window to the
        // foreground; pass that right on to the running instance alone.
        // SAFETY: plain Win32 call without pointers.
        unsafe { AllowSetForegroundWindow(owner) };
        client.write_all(request).await?;
        client.shutdown().await
    }

    /// The owner's pipe and the id of its process. A name an earlier run left
    /// behind may lead to another user's pipe by now, so the request goes
    /// only to a process of this user in this session.
    fn connect(data_dir: &Path) -> io::Result<(NamedPipeClient, u32)> {
        let nonce = std::fs::read_to_string(data_dir.join(PIPE_FILE))?;
        if nonce.len() != NONCE_BYTES * 2 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let client = ClientOptions::new().open(pipe_name(data_dir, &nonce))?;
        let owner = pipe_server(&client, Peer::SameSession)?;
        Ok((client, owner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap()
    }

    fn activation(activation_token: Option<&str>, links: &[&str]) -> Activation {
        Activation {
            activation_token: activation_token.map(str::to_owned),
            links: links.iter().map(|link| (*link).to_owned()).collect(),
        }
    }

    fn show(activation_token: Option<&str>) -> Request {
        Request::Show(activation(activation_token, &[]))
    }

    #[test]
    fn later_launches_reach_the_first_process_and_leave_it_running() {
        let runtime = runtime();
        let directory = tempfile::tempdir().unwrap();
        let Acquired::Primary(mut primary) =
            acquire(runtime.handle(), directory.path(), show(None)).unwrap()
        else {
            panic!("the first launch must own the profile");
        };
        assert!(!primary.can_reopen());
        let (shown_tx, shown_rx) = std::sync::mpsc::channel();
        primary.serve(runtime.handle(), move |activation| {
            shown_tx.send(activation).unwrap()
        });
        assert!(primary.can_reopen());

        assert!(matches!(
            acquire(
                runtime.handle(),
                directory.path(),
                show(Some("launcher-token_1"))
            )
            .unwrap(),
            Acquired::Forwarded
        ));
        assert_eq!(
            shown_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            activation(Some("launcher-token_1"), &[])
        );

        // A mail link opened while the application runs reaches it whole.
        let link = format!(
            "mailto:a+b@example.com?subject=Hi&body={}%0D%0Aend",
            "x".repeat(100_000)
        );
        let message = "mid:a%2Fb%28c%29@mail.example.com";
        let request = Request::Show(activation(None, &[&link, "mailto:", message]));
        assert!(matches!(
            acquire(runtime.handle(), directory.path(), request).unwrap(),
            Acquired::Forwarded
        ));
        assert_eq!(
            shown_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            activation(None, &[&link, "mailto:", message])
        );

        assert!(matches!(
            acquire(runtime.handle(), directory.path(), Request::Nothing).unwrap(),
            Acquired::Forwarded
        ));
        assert!(
            shown_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "a sign-in launch must not show the running window"
        );

        drop(primary);
        assert!(matches!(
            acquire(runtime.handle(), directory.path(), show(None)).unwrap(),
            Acquired::Primary(_)
        ));
    }

    #[test]
    fn launches_before_the_window_exists_wait_for_it() {
        let runtime = runtime();
        let directory = tempfile::tempdir().unwrap();
        let launch = |links: &[&str]| {
            let request = Request::Show(activation(None, links));
            acquire(runtime.handle(), directory.path(), request).unwrap()
        };
        let Acquired::Primary(mut primary) = launch(&[]) else {
            panic!("the first launch must own the profile");
        };
        let launches = Arc::new(Launches::default());
        let taken = Arc::clone(&launches);
        primary.serve(runtime.handle(), move |activation| taken.take(activation));

        let waiting = |count: usize| {
            let started = std::time::Instant::now();
            loop {
                match &*launches.0.lock().unwrap() {
                    Taken::Early(early) if early.len() == count => return,
                    _ => assert!(started.elapsed() < Duration::from_secs(5)),
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let early = "mailto:before-the-window@example.com";
        assert!(matches!(launch(&[early]), Acquired::Forwarded));
        waiting(1);
        assert!(
            crate::mailto_links::unopened().contains(&early.to_owned()),
            "a process that replaces this one gets the link"
        );
        // Most launches have no link, and still bring the window up.
        assert!(matches!(launch(&[]), Acquired::Forwarded));
        waiting(2);

        let (opened_tx, opened) = std::sync::mpsc::channel();
        launches.window_exists(move |activation| opened_tx.send(activation).unwrap());
        let next = || opened.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next(), activation(None, &[early]));
        assert_eq!(next(), activation(None, &[]));
        assert!(matches!(launch(&["mailto:"]), Acquired::Forwarded));
        assert_eq!(next(), activation(None, &["mailto:"]));
        assert!(opened.try_recv().is_err(), "each launch opens once");
    }

    #[test]
    fn profiles_are_independent() {
        let runtime = runtime();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        assert_ne!(profile_key(first.path()), profile_key(second.path()));
        let Acquired::Primary(_first) =
            acquire(runtime.handle(), first.path(), show(None)).unwrap()
        else {
            panic!("first profile");
        };
        assert!(matches!(
            acquire(runtime.handle(), second.path(), show(None)).unwrap(),
            Acquired::Primary(_)
        ));
    }

    /// The lock in the data directory, which only this user's processes can
    /// take, decides who owns the profile, not what listens on the endpoint.
    #[test]
    fn the_process_holding_the_lock_owns_the_profile() {
        let runtime = runtime();
        let directory = tempfile::tempdir().unwrap();
        let held = lock(directory.path()).unwrap().unwrap();
        assert!(matches!(
            acquire(runtime.handle(), directory.path(), Request::Nothing).unwrap(),
            Acquired::Forwarded
        ));
        drop(held);
        assert!(matches!(
            acquire(runtime.handle(), directory.path(), Request::Nothing).unwrap(),
            Acquired::Primary(_)
        ));
    }

    /// A process stuck in the graphics driver cannot end in order. It gives
    /// the profile up so that the one replacing it can own it at once.
    #[test]
    fn a_released_profile_can_be_owned_while_its_last_owner_still_runs() {
        let runtime = runtime();
        let directory = tempfile::tempdir().unwrap();
        let held = lock(directory.path()).unwrap().unwrap();
        unlock(&held);
        assert!(matches!(
            acquire(runtime.handle(), directory.path(), Request::Nothing).unwrap(),
            Acquired::Primary(_)
        ));
        drop(held);
    }

    /// Another user could create a pipe under a name known in advance and
    /// take this user's launches, so no two owners use the same one.
    #[cfg(windows)]
    #[test]
    fn each_owner_listens_under_a_new_pipe_name() {
        let runtime = runtime();
        let directory = tempfile::tempdir().unwrap();
        let named = || std::fs::read_to_string(directory.path().join("instance.pipe")).unwrap();
        let Acquired::Primary(first) =
            acquire(runtime.handle(), directory.path(), show(None)).unwrap()
        else {
            panic!("the first launch must own the profile");
        };
        let first_name = named();
        drop(first);
        let Acquired::Primary(_second) =
            acquire(runtime.handle(), directory.path(), show(None)).unwrap()
        else {
            panic!("the next launch must own the profile");
        };
        assert_ne!(named(), first_name);
    }

    /// Startup notification knows a start by its exact ID, and puts the app's
    /// name and the computer's into it.
    #[test]
    fn a_launcher_s_token_arrives_as_it_was() {
        for token in [
            "gnome-shell/Flectar Mail/2741-3-fedora_TIME1234567",
            "gnome-shell/Почта «Flectar»/2741-3-büro_TIME1234567",
            "gnome-shell/100% Mail/1-0-a%20b_TIME1",
            "%:gnome-shell",
            r#"a "quoted\" name"#,
        ] {
            let request = encode_show(&activation(Some(token), &["mailto:"]));
            assert_eq!(
                parse_show(&request),
                Some(activation(Some(token), &["mailto:"]))
            );
            // An app still running from before an update takes only a token of
            // printable ASCII, and shows no window for any other request.
            let first = request.split(|byte| *byte == b'\n').next().unwrap();
            let sent = first.strip_prefix(b"show ").unwrap();
            assert!(sent.len() <= 512 && sent.iter().all(u8::is_ascii_graphic));
        }
        // What such an app can use goes to it unchanged, and what the start
        // of an older version sends is taken as it is.
        for token in [
            "0b8a4f1e-6a0c-4c39-9d57-3f1f6f0a2b61_TIME1234567",
            "hc4kQ+/2jB0=",
            "app%20name/1",
            "100%",
        ] {
            let request = format!("show {token}\n").into_bytes();
            assert_eq!(encode_show(&activation(Some(token), &[])), request);
            assert_eq!(parse_show(&request), Some(activation(Some(token), &[])));
        }
    }

    #[test]
    fn only_well_formed_show_requests_are_accepted() {
        let round_trip = |activation: Activation| parse_show(&encode_show(&activation));
        assert_eq!(
            round_trip(activation(None, &[])),
            Some(activation(None, &[]))
        );
        assert_eq!(
            round_trip(activation(Some("abc:123"), &["mailto:a@example.com"])),
            Some(activation(Some("abc:123"), &["mailto:a@example.com"]))
        );
        // Invalid tokens are dropped by the sender rather than the request.
        for token in [
            "",
            "line\nbreak",
            "x".repeat(MAX_TOKEN + 1).as_str(),
            " ".repeat(MAX_TOKEN / 2).as_str(),
        ] {
            assert_eq!(
                round_trip(activation(Some(token), &["mailto:"])),
                Some(activation(None, &["mailto:"])),
                "{token:?}"
            );
        }
        // So are links the owner would refuse, and raw line breaks are
        // encoded the way the link means them.
        let too_long = format!("mailto:?body={}", "x".repeat(mailto::MAX_URI_BYTES));
        assert_eq!(
            round_trip(activation(
                None,
                &["https://example.com", &too_long, "mailto:?body=a\r\nb"]
            )),
            Some(activation(None, &["mailto:?body=a%0D%0Ab"]))
        );
        let many = vec!["mailto:a@example.com"; MAX_LAUNCH_LINKS + 3];
        assert_eq!(
            round_trip(activation(None, &many)).unwrap().links.len(),
            MAX_LAUNCH_LINKS
        );

        for request in [
            &b"quit\n"[..],
            b"show",
            b"show\nshow\n",
            b"show \n",
            b"show a b\n",
            b"shows\n",
            b"show \xff\n",
            b"show %:\n",
            b"show %:a%0Ab\n",
            b"show %:a%FFb\n",
            b"show\nhttps://example.com\n",
            b"show\nmailto:a@example.com",
            b"show\nmailto:a@example.com\n\n",
            b"mailto:a@example.com\n",
        ] {
            assert_eq!(parse_show(request), None, "{request:?}");
        }
        let largest = activation(
            Some(&"x".repeat(MAX_TOKEN)),
            &vec![
                &*format!("mailto:?body={}", "x".repeat(mailto::MAX_URI_BYTES - 13));
                MAX_LAUNCH_LINKS
            ],
        );
        assert_eq!(largest.links[0].len(), mailto::MAX_URI_BYTES);
        assert!(MAX_REQUEST as usize >= encode_show(&largest).len());
        assert_eq!(round_trip(largest.clone()), Some(largest));
    }
}
